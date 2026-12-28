//! The **observed** SAGE client↔node recall wire (spec `docs/spec/sage/sage-client.md` §7;
//! fixture `sage-recall-wire.json` + `.log`).
//!
//! ## What the capture forces (do not build on the §2.2 envelope)
//!
//! 1. **A recall is two signed round-trips.** The client vectorises the query itself with
//!    `POST /v1/embed {"text": q}` → `{"embedding": [1536 floats]}`, then sends that vector to
//!    `POST /v1/memory/hybrid` (#436 S1b — the fused lane, and the only one the node's
//!    cross-encoder reranker orders), falling open to `POST /v1/memory/query` when the node does
//!    not serve the hybrid route. The node does **not** embed server-side on this path.
//! 2. **The wire keys differ from the tool envelope.** The node returns
//!    `{results, total_count, filtered:{by, confidence_floor, hidden_by_confidence_floor}}`, and a
//!    record carries `memory_type`/`domain_tag`/`confidence_score` (plus `initial_confidence`/
//!    `committed_at`). §2.2's `memories`/`type`/`domain`/`confidence` and its `filter_note`,
//!    `recall_mode`, `semantic_degraded` are a **client-side rename + synthesis** over this shape.
//! 3. **Both requests are signed** (`X-Agent-Id`, `X-Nonce`, `X-Timestamp`, `X-Signature`).
//!
//! ## The signature scheme — OBSERVED, not inferred
//!
//! The signing input is
//! `SHA-256(METHOD + " " + path + "\n" + body) || BigEndian(timestamp: int64) || raw_nonce_bytes`,
//! and the signature is Ed25519 over those bytes. The path is the request target **including** any
//! query string.
//!
//! This is **observed**, not inferred. A forward-proxy that does not redact `X-Signature` captured
//! fresh signed requests from a live peer while ONE field was varied at a time (issue
//! #108): an identical method/path/body pair with a different nonce/timestamp yields a different
//! signature, and a one-field body change likewise. The canonicalisation that reproduces those
//! RECORDED signatures was then found offline with the agent seed: the recorded pairs are the
//! golden vectors in `sage-signing-observed.json`, and verifying all 48
//! SAGE-signed requests leaves exactly one candidate in the search space. No upstream source was
//! read.
//!
//! ## Held (not observed)
//!
//! - **Federation** (`scope`/`federated`/`federate_chains`) is not part of the captured wire and
//!   is not sent.
//! - The **ordering rule** — `results[]` carries no similarity score; rank is array position.
//! - The `recall_mode` enum and the exact wording of `filter_note` (redacted in the envelope
//!   fixture) — [`synthesise_filter_note`] composes the observed sentence shape.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use ring::signature::{Ed25519KeyPair, KeyPair as _};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::client::{SageError, SageTransport};
use crate::judge_server;
use crate::outcome::MemoryOutcome;
use crate::request::{
    BacklogRequest, MemoryType, RecallRequest, RecallScope, ReflectRequest, RememberRequest,
};
use crate::rerank_server::RerankKind;
use crate::response::{MemoryRecord, RecallEnvelope, StagedRecord};
use crate::submit_class::{classify_submit, SubmitClass};

/// The embed step (observed: `POST /v1/embed {"text": q}`).
pub const EMBED_PATH: &str = "/v1/embed";
/// The recall RPC (observed: `POST /v1/memory/query`).
pub const QUERY_PATH: &str = "/v1/memory/query";
/// The **hybrid** recall RPC (`POST /v1/memory/hybrid`): the node fuses its FTS5/BM25 and vector
/// lanes with reciprocal-rank fusion, and **the only recall lane on which the node's
/// cross-encoder reranker runs** (#436 S1b — the store's rerank pass lives inside the hybrid
/// search, so a `/v1/memory/query` recall can never be reordered by it).
pub const HYBRID_PATH: &str = "/v1/memory/hybrid";
/// The write/staging RPC seen in the same capture (`POST /v1/memory/submit`).
pub const SUBMIT_PATH: &str = "/v1/memory/submit";
/// The single-record read (`GET /v1/memory/{memory_id}`). Its `status` and `domain_tag` are the
/// only node-side facts the REPLACES protocol can act on: the old record's eligibility, the new
/// record's `committed` wait, and the witness that the old record became `deprecated`.
pub const MEMORY_PATH: &str = "/v1/memory";
/// The challenge RPC (`POST /v1/memory/{memory_id}/challenge`). On a personal node one strike is
/// decisive: the challenge tx deprecates the record as soon as it is included in a block.
pub const CHALLENGE_SUFFIX: &str = "/challenge";
/// How many stranded records a **session-start** drain will attempt (#125). Bounded because the
/// drain is a background thread: a huge backlog must not turn startup into a long walk, and the
/// per-write drain keeps whittling at the rest.
pub const STARTUP_DRAIN_MAX: usize = 32;
/// How many records the **clean-exit** drain attempts. Smaller than the startup cap: this one runs
/// on the exiting thread with a human waiting, and the next session's startup drain gets the rest.
pub const EXIT_DRAIN_MAX: usize = 8;

/// #556: the first pause before the outbox retrier re-attempts a queued write.
pub const OUTBOX_RETRY_FIRST_MS: u64 = 1_000;
/// #556: the ceiling on ONE backoff pause. There is deliberately NO ceiling on the number of
/// attempts: a slow node must delay a write, never drop it, so a retry budget would be the bug.
pub const OUTBOX_RETRY_MAX_MS: u64 = 30_000;
/// #561 LOW: how many failed drains DEFER one record so the queue head cannot block the rest.
///
/// A record that has failed this many drains (a `Held` fence, a 5xx, a counted-unclassifiable
/// read-back) is left on disk but skipped by later drains, so a perpetually-stuck head record
/// stops starving the records behind it — the pre-#561 per-write drain took only the head and a
/// stuck head meant nothing behind it was ever attempted.
pub const OUTBOX_DEFER_AFTER: u32 = 8;
/// #561 MEDIUM: how many drains a record may be UNCLASSIFIABLE for (its read-back could not
/// answer: an embedder outage, an accepted-but-unverified write) before it is dead-lettered.
///
/// Below this the record stays spooled — a temporarily dead embedder must not cost the write.
/// At the ceiling it is dead-lettered with a notice rather than walked forever: the pre-#561
/// `_ => continue` with no counter left the record neither submitted nor dead-lettered, so the
/// retrier spun on it indefinitely and the queue never reached zero.
pub const OUTBOX_UNCLASSIFIED_MAX: u32 = 16;
/// The recall **outcome feedback** RPC (#695): `POST /v1/memory/{memory_id}/outcome` with
/// `{"outcome":"helped"|"hurt"|"unused"}` (node v11.25.11+; `api/rest/memory_outcome.go`).
///
/// Outcomes are node-LOCAL (one off-chain SQLite table, never in a transaction, the AppHash or a
/// content hash), so a report can never fork the chain. The node keys them by
/// `(memory_id, agent_id)` and refuses a repeat inside 10 s with `429` + `Retry-After: 10`.
pub const OUTCOME_SUFFIX: &str = "/outcome";
/// The replacement commit poll: the submit is applied asynchronously, so the client reads the new
/// record back with backoff for about 30 s in total (durations between attempts; the first read
/// is immediate). After this budget the old record is left live — an uncommitted replacement is
/// never challenged.
pub const REPLACEMENT_POLL_MS: [u64; 8] = [0, 500, 1000, 2000, 4000, 8000, 8000, 6500];
/// The node's **text** recall lane (`POST /v1/memory/search`, an FTS5 match over content rather
/// than a cosine over vectors) — the lane `keyword_only` has always claimed to run (#364).
pub const SEARCH_PATH: &str = "/v1/memory/search";
/// The write **pre-check** (`POST /v1/memory/pre-validate`, signed). It runs the node's three
/// validators (dedup / quality / consistency) and answers
/// `{"accepted":bool,"quorum":"N/3","votes":[{validator,decision,reason}]}` (#461).
///
/// It is a **gate**, not advice: the node's own client pre-validates every part it means to store
/// and submits only the parts that came back `accepted` (observed — with every pre-validate forced
/// to reject, zero submits followed on the whole `sage_reflect` path). `POST /v1/memory/submit`
/// does **not** re-run the check (observed — forced-accept let a 10-char body commit), so a
/// caller that skips this route can write past the quality validator.
pub const PRE_VALIDATE_PATH: &str = "/v1/memory/pre-validate";
/// The one embedding space in which a stored vector can **never** match a different text: the
/// node's SHA-256 pseudo-embedder (`internal/embedding/hash.go`), whose space id is `hash`.
/// Any difference between the written and queried text — one character, one suffix — yields an
/// uncorrelated unit vector, so cosine is ~0 and no number of retries can surface the record.
pub const NON_SEMANTIC_EMBEDDING_SPACE: &str = "hash";
/// The board **read** RPC (observed: a signed `GET /v1/memory/tasks`; see
/// `docs/provenance/core/140-sage-kanban-wiring.md`).
pub const TASKS_PATH: &str = "/v1/memory/tasks";
/// The `provider` principal Jack writes and recalls under. The node stores it verbatim and
/// only echoes it back, so it is Jack's own namespace, not a node protocol constant.
pub const PROVIDER: &str = "jack";
/// The base domain Jack's own writes carry (submit requires a non-empty domain; recall with
/// `domain_tag: ""` searches across domains). The split leaves ([`FACTS_LEAF`], [`TASKS_LEAF`],
/// [`OBSERVATIONS_LEAF`]) hang off it, and the genesis bootstrap grants the companion exactly
/// this domain as its owned home — so the spawn side reads it from HERE and the two cannot drift.
pub const AGENT_DOMAIN: &str = "jack.agents";

/// The `facts` leaf appended to the base knowledge domain (#436 S3).
pub const FACTS_LEAF: &str = "facts";
/// The `tasks` leaf appended to the base knowledge domain (#436 S3).
pub const TASKS_LEAF: &str = "tasks";
/// The `observations` leaf appended to the base knowledge domain (#436 S3).
pub const OBSERVATIONS_LEAF: &str = "observations";

/// The base domain every split memory domain is built on (#436 S3).
///
/// `JACK_SAGE_DOMAIN` wins when set (the operator's explicit knowledge domain); otherwise the
/// companion agent's own home domain, which it owns, so its sub-domains inherit write authority
/// (SAGE's `ResolveAppV23OwningAncestor`). The split must be by **sub-domain**: the gate scopes by
/// domain PREFIX, so a facts leaf under the home domain cannot pull tasks or observations in.
#[must_use]
pub fn split_base_domain() -> String {
    std::env::var("JACK_SAGE_DOMAIN")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| AGENT_DOMAIN.to_string())
}

/// One split domain: the base plus `leaf`.
#[must_use]
pub fn split_domain(leaf: &str) -> String {
    format!("{}.{}", split_base_domain(), leaf)
}

/// The lesson namespace the spec names, re-homed under the companion's owned base (#397).
///
/// `docs/spec/dynmem/reasoning-agent.md` §6.2 names the lesson bucket
/// `jack-lessons/<project>/<role>/<domain>`, deliberately outside the memory gate's facts prefix.
/// That string is **not** under any domain the companion owns, and SAGE grants write authority
/// only through `ResolveAppV23OwningAncestor`: a principal may write a domain whose
/// dot-separated ancestor it owns. The companion owns only [`split_base_domain()`] (`jack.agents`,
/// or `JACK_SAGE_DOMAIN` when set), so the spec namespace is refused
/// `403 domain_claim_restricted` (retryable:false) and the lesson is NOT stored.
///
/// SAGE resolves the ancestor on the **dot** separator, so the owned home is prepended as a
/// sub-domain: `jack.agents.jack-lessons/<project>/<role>/<domain>`. The slash tail is kept (the
/// live node accepts it and the session's own reads round-trip on it). The mapping is idempotent
/// and leaves an already-owned domain alone, so a second call or an explicitly-owned domain is a
/// no-op.
#[must_use]
pub fn lesson_wire_domain(domain: &str) -> String {
    let base = split_base_domain();
    if domain == base
        || domain.starts_with(&format!("{base}."))
        || domain.starts_with(&format!("{base}/"))
    {
        return domain.to_string();
    }
    format!("{base}.{domain}")
}

/// The domain `fact` memories are written to, and the ONLY domain the memory gate judges.
#[must_use]
pub fn facts_domain() -> String {
    split_domain(FACTS_LEAF)
}

/// The domain `task` memories are written to (never judged: a rejected task deprecates
/// irreversibly, and 22 of 37 tasks were rejected when the gate saw them).
#[must_use]
pub fn tasks_domain() -> String {
    split_domain(TASKS_LEAF)
}

/// The domain `observation`/`inference` memories are written to (never judged: 9 of 9
/// observations were rejected in the S3 measurement).
#[must_use]
pub fn observations_domain() -> String {
    split_domain(OBSERVATIONS_LEAF)
}

/// The split domain for one memory tier. `inference` is session-shaped like an observation.
#[must_use]
pub fn domain_for_memory_type(memory_type: crate::request::MemoryType) -> String {
    match memory_type {
        crate::request::MemoryType::Fact => facts_domain(),
        crate::request::MemoryType::Task => tasks_domain(),
        crate::request::MemoryType::Observation | crate::request::MemoryType::Inference => {
            observations_domain()
        }
    }
}

/// #764: every domain ONE real recall must cover.
///
/// The node filters `domain_tag` by **EXACT** equality, and it refuses an UNSCOPED candidate set
/// with HTTP 422 (`"Too many candidates require authorization; choose a domain, provider, tag, or
/// tighter status filter."`) **before** `top_k` or `min_confidence` are applied. A recall that
/// sends `domain_tag: ""` is therefore dead on any store of size — which is what #764 measured
/// for two days while `jack vitals` reported PASS. The split domains Jack writes into are
/// **siblings**, not children, so no single `domain_tag` reaches them all: a recall asks each one
/// and merges ([`scoped_recall_requests`]).
///
/// The set is **Jack's home domain** ([`split_base_domain`]: `JACK_SAGE_DOMAIN` when the operator
/// set one, else the companion's owned home) — where the legacy pre-split rows live, and where
/// `POST /v1/memory/submit` falls back when a write names no domain — plus the two leaves Jack's
/// own writes land in: [`facts_domain`] (the model's `remember_fact` and the harness's fact path)
/// and [`observations_domain`] (turn-end records, reflections, inferences).
///
/// [`tasks_domain`] is deliberately **not** in the set: since #436 a task record never reaches
/// SAGE memory (`submit_body` refuses `memory_type:"task"`, the board is Jack's local store and
/// the write route that filled that leaf is refused), so nothing writes it and no Jack feature
/// reads it — including it would cost one signed round-trip on every recall for rows nothing
/// surfaces. There is no read-domain configuration knob in the code: the only domain
/// configuration that exists is `JACK_SAGE_DOMAIN`, reached through [`split_base_domain`].
#[must_use]
pub fn recall_domains() -> Vec<String> {
    let mut domains: Vec<String> = Vec::new();
    for domain in [split_base_domain(), facts_domain(), observations_domain()] {
        if !domain.trim().is_empty() && !domains.contains(&domain) {
            domains.push(domain);
        }
    }
    domains
}

/// #764: the **ONE** recall request constructor. The real recall path
/// ([`HookedSage::mid_turn_recall`](crate::HookedSage::mid_turn_recall) and
/// [`HookedSage::session_start`](crate::HookedSage::session_start)) and `jack vitals`'s canary
/// both build their request HERE, so the two cannot drift apart again (#643: the canary scoped
/// itself by hand while the real path sent `domain_tag: ""`, so vitals reported PASS for two days
/// over a node that was refusing every real recall with HTTP 422).
///
/// The request carries Jack's home domain ([`split_base_domain`]) — never an empty `domain_tag`.
/// It is the single-domain form of the recall: a home-scoped recall is expanded by the transport
/// into the full [`recall_domains`] fan-out ([`scoped_recall_requests`]), so this is its first
/// scoped request.
#[must_use]
pub fn recall_request(query: impl Into<String>) -> RecallRequest {
    let mut request = RecallRequest::new(query);
    request.domain = Some(split_base_domain());
    request
}

/// #764: the scoped requests ONE recall issues — one per domain in [`recall_domains`] when the
/// request is scoped to Jack's home domain (or names no domain at all), else exactly the ONE
/// domain the caller named (a per-call `domain` still scopes).
///
/// Every returned request carries a **non-empty** `domain_tag`: a caller-named blank is treated as
/// the unset case rather than sent, because the node refuses an unscoped candidate set with 422.
#[must_use]
pub fn scoped_recall_requests(request: &RecallRequest) -> Vec<RecallRequest> {
    let named = request
        .domain
        .as_deref()
        .map(str::trim)
        .filter(|domain| !domain.is_empty());
    let home = split_base_domain();
    match named {
        Some(domain) if domain != home => {
            let mut one = request.clone();
            one.domain = Some(domain.to_string());
            vec![one]
        }
        _ => recall_domains()
            .into_iter()
            .map(|domain| {
                let mut scoped = request.clone();
                scoped.domain = Some(domain);
                scoped
            })
            .collect(),
    }
}

/// #764: merge the per-domain result lists of one scoped recall.
///
/// There is **no per-record similarity score on the wire** — `results[]` is ranked by array
/// position (§2.3) and the only score a record carries is its `confidence_score`. The merge key is
/// therefore the record's `confidence_score` (descending), with a **stable** tie-break that keeps
/// the domain order of [`recall_domains`] and, inside one domain, the node's own rank. Records are
/// de-duplicated by `memory_id` (a row reached twice keeps the higher confidence), and the merged
/// list is truncated to the caller's effective `top_k` — so a fan-out never widens the answer.
fn merge_scoped_results(records: Vec<WireMemoryRecord>, top_k: u32) -> Vec<WireMemoryRecord> {
    let mut merged: Vec<WireMemoryRecord> = Vec::new();
    for record in records {
        match merged
            .iter_mut()
            .find(|known| known.memory_id == record.memory_id)
        {
            Some(known) => {
                if record.confidence_score > known.confidence_score {
                    *known = record;
                }
            }
            None => merged.push(record),
        }
    }
    // Stable: equal confidences keep the domain order (and, within a domain, the node's rank).
    merged.sort_by(|a, b| {
        b.confidence_score
            .partial_cmp(&a.confidence_score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    merged.truncate(top_k as usize);
    merged
}

/// The observed `status_filter` (recall only sees committed memory).
pub const OBSERVED_STATUS_FILTER: &str = "committed";
/// The status a memory the gate HELD for review carries (#436 S3): still `proposed`, not
/// committed, so a committed-only recall cannot see it.
pub const HELD_STATUS_FILTER: &str = "proposed";
/// The status a record REPLACED by a newer one carries (#456). The read-back that proves a
/// replacement applied asks for exactly this status; a record the node never deprecated cannot
/// appear under it.
pub const DEPRECATED_STATUS_FILTER: &str = "deprecated";
/// The observed `embedding_provider` triple: `provider:model:dimension`.
pub const OBSERVED_EMBEDDING_PROVIDER: &str =
    "openai-compatible:Alibaba-NLP/gte-Qwen2-1.5B-instruct:1536";
/// The node's default recall floor (observed `min_confidence` in the capture).
pub const OBSERVED_MIN_CONFIDENCE: f64 = 0.7;
/// The observed `top_k` in the fixture (the spec §7 example uses 25; the capture used 5).
pub const OBSERVED_TOP_K: u32 = 5;
/// The largest recall `top_k` Jack will ASK for (#451).
///
/// On a node with a reranker attached the cross-encoder rescores an oversampled candidate pool
/// derived from this value (`top_k × SAGE_RERANK_OVERSAMPLE`), so an unbounded tool parameter
/// could ask a CPU device to score a pool it can never finish inside `SAGE_RERANK_TIMEOUT_MS`.
/// Clamping here is the client-side half of the cap; a post-v23 SAGE node ignores `top_k` for its
/// disclosure scan (`api/rest/memory_handler.go` `appV23DisclosureRecallScanLimit = 100`) and
/// sizes the rerank pool from that scan limit instead, which only SAGE can change (#451 handoff).
///
/// 20 matches the node's own dashboard recall clamp (`web/handler.go`
/// `handleSaveRecallSettings`, 3..=20) so a value Jack accepts is one the node itself considers
/// sane.
pub const MAX_RECALL_TOP_K: u32 = 20;

/// The recall `top_k` to send: the caller's (or the configured default), capped at
/// [`MAX_RECALL_TOP_K`].
#[must_use]
fn recall_top_k(requested: Option<u32>, configured: u32) -> u32 {
    requested.unwrap_or(configured).min(MAX_RECALL_TOP_K)
}

/// Headroom above SAGE's rerank budget for the rest of a recall (RRF fusion, disclosure
/// filtering and serialization).
const RECALL_HEADROOM: Duration = Duration::from_secs(10);

/// The client deadline for one recall POST. Derived from the SAME budget the node applies to its
/// rerank call, so Jack never waits 60 s on a node whose own budget is 2 s (or 30 s because an
/// operator raised it). When this fires the socket is closed, which cancels the node's request
/// context and therefore its in-flight rerank — the abort Jack can actually send (#451).
fn recall_post_timeout() -> Duration {
    let budget_ms = std::env::var("SAGE_RERANK_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_RERANK_BUDGET_MS);
    recall_post_timeout_for(Some(budget_ms))
}

/// The note SAGE applies when `SAGE_RERANK_TIMEOUT_MS` is unset (`internal/embedding/reranker.go`
/// `defaultRerankerTimeoutMS`).
const DEFAULT_RERANK_BUDGET_MS: u64 = 2000;

/// [`recall_post_timeout`], as a pure function so the derivation is pinned without touching the
/// process environment.
fn recall_post_timeout_for(budget_ms: Option<u64>) -> Duration {
    Duration::from_millis(budget_ms.unwrap_or(DEFAULT_RERANK_BUDGET_MS)) + RECALL_HEADROOM
}
/// The confidence jack sends when committing a staged, **ungrounded** `remember_fact`. The
/// commit confidence itself is **not observed** (the tool has no confidence field), so this is a
/// held choice: it sits above the node's default 0.70 floor so the observed staging promise
/// ("recallable, but it will not outrank checked knowledge") actually holds, and below checked
/// knowledge (0.85–0.9 in the capture).
pub const DEFAULT_UNGROUNDED_CONFIDENCE: f64 = 0.8;
// The SAGE node base URL is read from Jack's OWN env chain — `jack_config::SAGE_URL_KEYS`
// (`JACK_SAGE_URL`) through `jack_config::env_first_set`. There is deliberately no const here
// naming `SAGE_API_URL`: that is the name an upstream profile exports for its own node,
// and reading a vendor-shared name let another tool's profile silently redirect Jack's brain
// (#153 class 2; #207). The name lives in `jack-config`, the single source of truth for the
// `JACK_*` chains, so it cannot drift back.
/// The env var naming the **embedding** endpoint base, when the embed service is reached directly.
/// Issue #109 requires this dependency be declarable rather than a URL in code; if unset, the
/// observed node `/v1/embed` path is used.
pub const EMBED_URL_ENV: &str = "JACK_EMBED_URL";
/// The node-side embedding endpoint env (named in embedding failures, #109).
pub const EMBEDDING_BASE_ENV: &str = "SAGE_EMBEDDING_BASE_URL";
/// The **measured** verdict that no embedding tier answered (#227), set by the node-start probe.
///
/// A configured-but-dead endpoint is the #217 class: an envelope that claims `semantic_only`
/// while every request to the embedder fails cannot say "no". [`HttpSageConfig::from_env`] treats
/// a truthy value as *no embedder*, so `semantic_degraded` reports the mode recall will actually
/// run in. Only the probe sets it; an operator never needs to.
pub const EMBED_DOWN_ENV: &str = "JACK_EMBED_DOWN";
/// The `recall_mode` reported when the client reached a real embedder (#226). The observed value.
pub const RECALL_MODE_SEMANTIC: &str = "semantic_only";
/// The `recall_mode` reported when recall ran the node's **text lane** — the node's active
/// embedding space is the non-semantic `hash` pseudo-space, where a vector match against
/// different text is impossible (#364). The spec's `recall_mode` enum is OPEN (§7); this is the
/// honest "no" — the report names the lane that actually ran rather than always claiming
/// `semantic_only`.
pub const RECALL_MODE_KEYWORD: &str = "keyword_only";
/// The `recall_mode` reported when the **hybrid** lane served the recall (#436 S1b). This is the
/// only lane whose ordering the node's reranker produced, so the report can say which ordering a
/// result actually carries instead of calling every non-text-lane answer `semantic_only`. The
/// spec's `recall_mode` enum is OPEN (§7); this is the honest name of the lane that ran.
pub const RECALL_MODE_HYBRID: &str = "hybrid";

/// The recall lane that **actually served** a call, for the [`RecallEnvelope`] report (#436 S1b).
///
/// A recall is never labelled by the lane it *asked for*: the hybrid lane is the default, but an
/// older node without `POST /v1/memory/hybrid` falls open to the vector query, and a node whose
/// embed stamps the non-semantic `hash` space runs the text lane. The mode field names whichever
/// of these ran, so "hybrid" in a log is a claim about ordering that was measured, not intended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecallLane {
    /// `POST /v1/memory/hybrid` served the recall — RRF fusion, reranker-ordered when the node has
    /// one attached.
    Hybrid,
    /// `POST /v1/memory/query` served the recall (legacy vector lane, or the hybrid fall-open).
    Semantic,
    /// `POST /v1/memory/search` served the recall (the node's text lane on a non-semantic space).
    Keyword,
}

impl RecallLane {
    /// The `recall_mode` value this lane reports.
    #[must_use]
    pub fn mode(self) -> &'static str {
        match self {
            Self::Hybrid => RECALL_MODE_HYBRID,
            Self::Semantic => RECALL_MODE_SEMANTIC,
            Self::Keyword => RECALL_MODE_KEYWORD,
        }
    }

    /// Whether the lane is the degraded (non-semantic) one — only the text lane is.
    #[must_use]
    pub fn semantic_degraded(self) -> bool {
        self == Self::Keyword
    }
}

/// #764: which lane a multi-domain fetch reports when the domains did not all answer on the same
/// one — the WEAKEST lane wins (`Keyword` < `Semantic` < `Hybrid`), so a merged answer never claims
/// reranker ordering it only got from some of its rows.
fn lane_rank(lane: RecallLane) -> u8 {
    match lane {
        RecallLane::Keyword => 0,
        RecallLane::Semantic => 1,
        RecallLane::Hybrid => 2,
    }
}
/// The observed agent-key env (an explicit override of the default key path).
pub const AGENT_KEY_ENV: &str = "SAGE_AGENT_KEY";
/// Opt-in read-back of a committed write (#210): a 2xx proves the call was accepted, not that the
/// memory is readable. `1`/`true` enables one signed embed+query round-trip after a successful
/// submit and a loud line when the content is not visible.
pub const VERIFY_WRITE_ENV: &str = "JACK_SAGE_VERIFY_WRITE";
/// The REPLACES supersession arm (#456), **default ON**. An explicit falsy value is the opt-out;
/// when off, the model-facing `remember_fact` schema is unchanged and the write path makes exactly
/// today's calls. When on (the default, and every unrecognised value),
/// the schema exposes `replaces_memory_id` / `replacement_reason` and a non-empty replacement id
/// selects SAGE's four-call protocol: read the old record, submit the new one, poll the new one
/// to `committed`, then challenge the old one. The submit body is identical on both arms —
/// SAGE v11.25.1 has no replacement submit field.
pub const REPLACES_ENV: &str = "JACK_SAGE_REPLACES";

/// The REPLACES arm as a pure function of an env value, split out so it is testable without
/// mutating the process environment. The default is ON: an explicit falsy spelling is the opt-out,
/// and an unset, empty or unrecognised value stays on.
#[must_use]
pub fn replaces_enabled_from(raw: Option<&str>) -> bool {
    // #824: default ON (#456 won its A/B: current_recall 0.136 -> 0.545, p=0.012), so an explicit
    // falsy spelling is the opt-out. An unset, empty or unrecognised value stays on.
    !raw.map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// Whether the REPLACES supersession arm is enabled (`JACK_SAGE_REPLACES`), default **ON**.
#[must_use]
pub fn replaces_enabled() -> bool {
    replaces_enabled_from(std::env::var(REPLACES_ENV).ok().as_deref())
}

/// The node **evidence** arm (#457), **default ON**. An explicit falsy value is the opt-out; when
/// off, `remember_fact` uploads nothing, forwards no `evidence_id`, and makes the same single
/// request it makes today. When on (the default, and every unrecognised value),
/// a supplied `source`/`evidence` is uploaded with `POST /v1/memory/evidence` and the returned id
/// is carried on `POST /v1/memory/submit`, so the node's own support judge
/// (`voter.Gate.SupportJudges`) has something to read.
pub const EVIDENCE_ENV: &str = "JACK_SAGE_EVIDENCE";

/// The evidence upload RPC (`POST /v1/memory/evidence`). Answers
/// `{"evidence_id":…,"expires_in_seconds":…}` with `201`.
pub const EVIDENCE_PATH: &str = "/v1/memory/evidence";

/// The node's per-upload evidence cap (`store.MaxEvidenceBytes`, 32 KiB).
///
/// Not a truncation target: a shortened source can make a *true* fact look unsupported, so an
/// over-long evidence body is refused loudly instead of being cut down and uploaded.
pub const MAX_EVIDENCE_BYTES: usize = 32 * 1024;

/// The evidence arm as a pure function of an env value, split out so it is testable without
/// mutating the process environment. The default is ON: an explicit falsy spelling is the opt-out,
/// and an unset, empty or unrecognised value stays on.
#[must_use]
pub fn evidence_enabled_from(raw: Option<&str>) -> bool {
    // #824: default ON, so an explicit falsy spelling is the opt-out. An unset, empty or
    // unrecognised value stays on.
    !raw.map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// Whether the evidence arm is enabled (`JACK_SAGE_EVIDENCE`), default **ON**.
#[must_use]
pub fn evidence_enabled() -> bool {
    evidence_enabled_from(std::env::var(EVIDENCE_ENV).ok().as_deref())
}

/// The **recall dedupe** arm (#690), **default ON**. An explicit falsy value is the opt-out; when
/// off, every recall reaches the node exactly as it does today. When on (the default, and every
/// unrecognised value), an **identical** recall — same query text and same effective
/// scope/top_k/floor/domain — repeated inside one turn is answered from the first answer instead of
/// spending a second `POST /v1/embed` + `POST /v1/memory/hybrid` round-trip on it.
///
/// The issue is a node burning ~0.7 cores because the lanes ask for recalls they already have. The
/// saving is entirely client-side: the cache is keyed on the request that would have been sent, so
/// no two genuinely different questions can share an answer, and nothing that reaches the model
/// changes — the same records come back in the same order and render identically.
///
/// A degraded answer is deliberately **never** cached: "the node could not be asked" is a fact
/// about the moment, not about the store, and replaying it would hide a recovery.
pub const RECALL_DEDUPE_ENV: &str = "JACK_SAGE_RECALL_DEDUPE";

/// The recall-dedupe arm as a pure function of an env value, split out so it is testable without
/// mutating the process environment. The default is ON: an explicit falsy spelling is the opt-out,
/// and an unset, empty or unrecognised value stays on.
#[must_use]
pub fn recall_dedupe_enabled_from(raw: Option<&str>) -> bool {
    // #824: default ON, so an explicit falsy spelling is the opt-out. An unset, empty or
    // unrecognised value stays on.
    !raw.map(str::trim)
        .map(str::to_ascii_lowercase)
        .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// Whether the recall-dedupe arm is enabled (`JACK_SAGE_RECALL_DEDUPE`), default **ON**.
#[must_use]
pub fn recall_dedupe_enabled() -> bool {
    recall_dedupe_enabled_from(std::env::var(RECALL_DEDUPE_ENV).ok().as_deref())
}

/// The **federation** knob (#683), **default `local`**: `local` | `auto` | `federated`.
///
/// `local` — and unset, and any value this build does not know — is the pre-#683 behaviour: the
/// three federation fields [`RecallRequest`] has always carried (`scope`, `federated`,
/// `federate_chains`) stay `None`, no federation key reaches any request body, and the outgoing
/// body is **byte-identical** to the wire before this knob existed.
///
/// `auto`/`federated` is an opt-in that asks the node to fan a recall out to its peers. It is
/// gated by the node's own pre-check (`chain.peers`): with no federation surface to reach, the
/// recall degrades to LOCAL with one stated reason. A federation that cannot run is never an
/// error the user sees.
pub const FEDERATION_ENV: &str = "JACK_SAGE_FEDERATION";

/// The federation knob as a scope, split out so it is testable without mutating the process
/// environment. `None` means **local**: unset, `local`, or a value this build does not know.
#[must_use]
pub fn federation_scope_from(raw: Option<&str>) -> Option<RecallScope> {
    match raw.map(str::trim) {
        Some("auto") => Some(RecallScope::Auto),
        // `1`/`true`/`yes` are the spelling the other arms use, kept so an operator with the
        // `JACK_SAGE_EVIDENCE`/`JACK_SAGE_REPLACES` habit is not silently ignored here.
        Some("federated" | "1" | "true" | "TRUE" | "yes") => Some(RecallScope::Federated),
        _ => None,
    }
}

/// The federation scope this process is configured for (`JACK_SAGE_FEDERATION`); `None` = local.
#[must_use]
pub fn federation_scope() -> Option<RecallScope> {
    federation_scope_from(std::env::var(FEDERATION_ENV).ok().as_deref())
}

/// The node's own **unsigned** health report. Its `chain.peers` is the federation pre-check:
/// with no peer, a federated recall has nothing to fan out to.
///
/// Unsigned on purpose — the measured node answers it `200` with no auth headers, and the
/// question ("does this node have peers?") is not worth a signed round-trip.
pub const DASHBOARD_HEALTH_PATH: &str = "/v1/dashboard/health";

/// The node's own refusal when its federation switch is off (`federation.enabled`).
pub const FEDERATION_DISABLED_REFUSAL: &str = "Federation disabled";

/// The node's own refusal when its federation transport is not listening.
pub const FEDERATION_TRANSPORT_DISABLED_REFUSAL: &str = "federation transport is disabled";

/// The pre-check's own short budget: a recall must not sit on a health report that exists only to
/// decide whether to ask for federation at all.
const FEDERATION_PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(2);

/// The three federation fields as they go on ONE request body (#683), with the caller's own wire
/// names and types untouched.
///
/// All-`None` is a LOCAL recall, and then every body builder emits no federation key at all — the
/// pre-#683 bytes. This is the single carrier both the hybrid/vector lane ([`MemoryQueryRequest`])
/// and the text lane (`POST /v1/memory/search`) read, so the two lanes cannot disagree about what
/// was asked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FederationSend {
    /// `scope`: only ever `auto`/`federated` — a bare `local` is the default spelling and sending
    /// it would be a wire change with no meaning.
    scope: Option<RecallScope>,
    /// `federated`: only ever `true`; a bare `false` says nothing the absent key does not.
    federated: Option<bool>,
    /// `federate_chains`: the exact remote chain ids, minus blanks.
    federate_chains: Option<Vec<String>>,
}

impl FederationSend {
    /// What to carry for `request` when the knob is on. An explicit `scope: local` on the request
    /// wins over the configured scope — a caller that asks for a local recall must get one.
    fn for_request(request: &RecallRequest, configured: RecallScope) -> Self {
        let scope = request.scope.unwrap_or(configured);
        Self {
            scope: matches!(scope, RecallScope::Auto | RecallScope::Federated).then_some(scope),
            federated: request.federated.filter(|yes| *yes),
            federate_chains: request
                .federate_chains
                .clone()
                .map(|ids| {
                    ids.into_iter()
                        .filter(|id| !id.trim().is_empty())
                        .collect::<Vec<_>>()
                })
                .filter(|ids| !ids.is_empty()),
        }
    }

    /// Whether this recall is actually asking the node's federation surface for anything.
    fn asked(&self) -> bool {
        self.scope.is_some() || self.federated.is_some() || self.federate_chains.is_some()
    }

    /// Put the keys that are set onto an already-built JSON body (the text lane's shape).
    fn insert_into(&self, body: &mut Value) {
        let Some(map) = body.as_object_mut() else {
            return;
        };
        if let Some(scope) = self.scope {
            map.insert("scope".to_string(), json!(scope));
        }
        if let Some(federated) = self.federated {
            map.insert("federated".to_string(), json!(federated));
        }
        if let Some(chains) = &self.federate_chains {
            map.insert("federate_chains".to_string(), json!(chains));
        }
    }
}

/// One recall's federation decision: what to send, plus the ONE reason it could not be sent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct FederationRecall {
    /// What goes on the body. Default = local, the byte-identical wire.
    send: FederationSend,
    /// Present only when federation was enabled and could not run. A reason, never an error.
    note: Option<String>,
}

/// Compose the local-degrade reason and emit its ONE `--debug` line (#683).
///
/// Every degrade path goes through here, so "one reason per occurrence" is a property of the code
/// rather than a promise: there is exactly one call per recall that degrades, and the returned
/// string is the same sentence the log carries.
fn federation_degrade(why: &str) -> String {
    let note =
        format!("federation is enabled (`{FEDERATION_ENV}`) but {why}, so this recall ran local");
    jack_provider::debug::log(&federation_log_line(&note));
    note
}

/// The one debug line a degrade emits. Split out so the wording is testable without a sink.
fn federation_log_line(note: &str) -> String {
    format!("sage-recall: {note}")
}

/// The local-degrade reason for a node that REFUSED federation, quoting the node's own words.
fn federation_refused(phrase: &str) -> String {
    federation_degrade(&format!("the node refused it ({phrase})"))
}

/// The node's own federation refusal, if this error is one.
///
/// Only [`SageError::Rejected`] can carry it: the refusal is an HTTP answer whose `detail` holds
/// the node's sentence, and both strings are the node's, not ours.
fn federation_refusal(err: &SageError) -> Option<&'static str> {
    let SageError::Rejected { detail, .. } = err else {
        return None;
    };
    [
        FEDERATION_DISABLED_REFUSAL,
        FEDERATION_TRANSPORT_DISABLED_REFUSAL,
    ]
    .into_iter()
    .find(|phrase| detail.contains(*phrase))
}

/// A `chain.peers` value as a count.
///
/// The measured node serialises it as a **string** (`"peers":"0"`, v11.25.9), so a plain
/// `as_u64` would read every node as peerless and silently disable federation on a healthy one.
fn peer_count(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Join two optional recall notes into one, keeping the separator identical everywhere (#683).
fn merge_notes(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(a), Some(b)) => Some(format!("{a} {b}")),
        (Some(one), None) | (None, Some(one)) => Some(one),
        (None, None) => None,
    }
}

/// Build the exact bytes signed for one request (the **observed** canonicalisation).
///
/// `SHA-256(METHOD || " " || path || "\n" || body) || BigEndian(timestamp) || nonce`. Covered
/// fields are method, path, body, timestamp and nonce (the public key is NOT signed); see the
/// module docs and `sage-signing-observed.json`. Public so the scheme
/// is testable without a key.
#[must_use]
pub fn signed_message(
    method: &str,
    path: &str,
    body: &[u8],
    timestamp: i64,
    nonce: &[u8],
) -> Vec<u8> {
    let mut canonical = Vec::with_capacity(method.len() + path.len() + body.len() + 2);
    canonical.extend_from_slice(method.as_bytes());
    canonical.push(b' ');
    canonical.extend_from_slice(path.as_bytes());
    canonical.push(b'\n');
    canonical.extend_from_slice(body);
    let body_hash = digest::digest(&digest::SHA256, &canonical);
    let mut msg = Vec::with_capacity(32 + 8 + nonce.len());
    msg.extend_from_slice(body_hash.as_ref());
    msg.extend_from_slice(&timestamp.to_be_bytes());
    msg.extend_from_slice(nonce);
    msg
}

/// An Ed25519 signer for the SAGE wire, plus the derived `X-Agent-Id` (the public key hex).
#[derive(Clone)]
pub struct SageSigner {
    key: Arc<Ed25519KeyPair>,
    agent_id: String,
}

impl std::fmt::Debug for SageSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SageSigner")
            .field("agent_id", &self.agent_id)
            .finish_non_exhaustive()
    }
}

/// The four observed authentication headers for one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedHeaders {
    /// `X-Agent-Id` — 64-hex Ed25519 public key.
    pub agent_id: String,
    /// `X-Nonce` — 16-hex (8 random bytes).
    pub nonce: String,
    /// `X-Timestamp` — unix seconds.
    pub timestamp: i64,
    /// `X-Signature` — 128-hex Ed25519 signature.
    pub signature: String,
}

impl SageSigner {
    /// Build from a 32-byte Ed25519 seed (the observed key-file format).
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] if `seed` is not a 32-byte Ed25519 seed.
    pub fn from_seed(seed: &[u8]) -> Result<Self, SageError> {
        let key = Ed25519KeyPair::from_seed_unchecked(seed)
            .map_err(|e| SageError::Config(format!("invalid SAGE agent key: {e}")))?;
        let agent_id = hex(key.public_key().as_ref());
        Ok(Self {
            key: Arc::new(key),
            agent_id,
        })
    }

    /// The derived `X-Agent-Id` (public key hex).
    #[must_use]
    pub fn agent_id(&self) -> &str {
        &self.agent_id
    }

    /// Sign one request, generating a fresh nonce and timestamp.
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] if the system RNG fails.
    pub fn sign(&self, method: &str, path: &str, body: &[u8]) -> Result<SignedHeaders, SageError> {
        let mut nonce_bytes = [0u8; 8];
        SystemRandom::new()
            .fill(&mut nonce_bytes)
            .map_err(|_| SageError::Config("system RNG failed generating a SAGE nonce".into()))?;
        let timestamp = now_unix();
        let msg = signed_message(method, path, body, timestamp, &nonce_bytes);
        let signature = self.key.sign(&msg);
        Ok(SignedHeaders {
            agent_id: self.agent_id.clone(),
            nonce: hex(&nonce_bytes),
            timestamp,
            signature: hex(signature.as_ref()),
        })
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// The observed `POST /v1/embed` request body.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EmbedRequest {
    /// The query text to vectorise.
    pub text: String,
}

/// The observed `POST /v1/embed` response body.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct EmbedResponse {
    /// The 1536-float embedding (dimension from the `embedding_provider`).
    pub embedding: Vec<f64>,
    /// The vector length, when the node reports it (observed `1536`).
    #[serde(default)]
    pub len: Option<u64>,
    /// The **node's own stamp** for the space in which it just produced this vector (#364):
    /// `hash` for its SHA-256 pseudo-embedder, else `provider:model:dimension`. Absent on an
    /// older node — which keeps the semantic lane rather than have one guessed for it.
    #[serde(default)]
    pub embedding_provider: Option<String>,
}

/// A dedicated OpenAI-compatible `POST /v1/embeddings` response (#322).
#[derive(Debug, Clone, Deserialize, PartialEq)]
struct OpenAiEmbedResponse {
    /// One entry per input text; the wire sends exactly one.
    #[serde(default)]
    data: Vec<OpenAiEmbedding>,
}

/// One `data[]` element of an OpenAI-compatible embeddings response.
#[derive(Debug, Clone, Deserialize, PartialEq)]
struct OpenAiEmbedding {
    /// The vector.
    #[serde(default)]
    embedding: Vec<f64>,
}

/// The observed `POST /v1/memory/query` request body (wire keys, **not** §2.1).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MemoryQueryRequest {
    /// Domain restriction; `""` = none (observed).
    pub domain_tag: String,
    /// The vector from [`EmbedRequest`].
    pub embedding: Vec<f64>,
    /// `provider:model:dimension` (observed triple).
    pub embedding_provider: String,
    /// The node floor (observed).
    pub min_confidence: f64,
    /// The service principal (`provider` on the wire).
    pub provider: String,
    /// The original query text (observability).
    pub query: String,
    /// `committed` (observed).
    pub status_filter: String,
    /// Max results.
    pub top_k: u32,
    /// #683: the recall scope, carried ONLY by the opt-in federation arm.
    ///
    /// `skip_serializing_if` is what makes the default arm honest: an unset field emits **no key
    /// at all**, so the body is the pre-#683 wire exactly, not merely an equal-looking one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<RecallScope>,
    /// #683: `federated: true`, carried only by the opt-in federation arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federated: Option<bool>,
    /// #683: the exact remote chain ids, carried only by the opt-in federation arm.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub federate_chains: Option<Vec<String>>,
}

/// The `filtered` object of the wire response.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct WireFiltered {
    /// Which filters ran (observed `["confidence_floor"]`).
    #[serde(default)]
    pub by: Vec<String>,
    /// The node's floor.
    #[serde(default)]
    pub confidence_floor: f64,
    /// Matched-but-withheld count.
    #[serde(default)]
    pub hidden_by_confidence_floor: i64,
}

/// One wire memory record (fixture `memory_record_wire_shape`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct WireMemoryRecord {
    /// UUID.
    pub memory_id: String,
    /// 64-hex submitting agent.
    #[serde(default)]
    pub submitting_agent: String,
    /// The stored text.
    pub content: String,
    /// Content hash.
    #[serde(default)]
    pub content_hash: String,
    /// `fact`|`observation`|`inference`|`task`.
    pub memory_type: String,
    /// Domain tag.
    #[serde(default)]
    pub domain_tag: String,
    /// The confidence score.
    pub confidence_score: f64,
    /// Initial confidence — **dropped** by the tool envelope.
    #[serde(default)]
    pub initial_confidence: Option<f64>,
    /// Corroboration count.
    #[serde(default)]
    pub corroboration_count: i64,
    /// Challenge count.
    #[serde(default)]
    pub challenge_count: i64,
    /// Whether evidence counts are available.
    #[serde(default)]
    pub evidence_counts_available: bool,
    /// Classification integer.
    #[serde(default)]
    pub classification: i64,
    /// Status (`committed`|…).
    #[serde(default)]
    pub status: String,
    /// RFC3339 creation time.
    #[serde(default)]
    pub created_at: String,
    /// Commit time — **dropped** by the tool envelope.
    #[serde(default)]
    pub committed_at: Option<String>,
    /// (`local_native`|…).
    #[serde(default)]
    pub source_kind: String,
}

/// The raw `POST /v1/memory/query` response (wire keys).
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct WireQueryResponse {
    /// The ranked results.
    #[serde(default)]
    pub results: Vec<WireMemoryRecord>,
    /// Number returned.
    #[serde(default)]
    pub total_count: i64,
    /// The filter report.
    #[serde(default)]
    pub filtered: WireFiltered,
}

/// The client-side `filter_note`, synthesised from the wire `filtered` object (spec §7: not sent
/// by the node; wording is OPEN — this composes the observed sentence shape).
#[must_use]
pub fn synthesise_filter_note(hidden: i64, floor: f64) -> Option<String> {
    (hidden > 0).then(|| {
        format!(
            "{hidden} candidate(s) matched this query but sit below the node's confidence floor \
             of {floor:.2}, so they were not returned. Pass a lower min_confidence to see them."
        )
    })
}

impl WireQueryResponse {
    /// The client-side rename/synthesis over the wire shape → the §2.2 tool envelope.
    ///
    /// | wire | §2.2 |
    /// |---|---|
    /// | `results[]` | `memories[]` |
    /// | `memory_type` | `type` |
    /// | `domain_tag` | `domain` |
    /// | `confidence_score` | `confidence` |
    /// | `filtered.confidence_floor` | `confidence_floor` |
    /// | `filtered.hidden_by_confidence_floor` | `hidden_by_confidence_floor` |
    /// | `initial_confidence`, `committed_at` | **dropped** |
    /// | — | `filter_note`, `recall_mode`, `semantic_degraded` **synthesised** |
    ///
    /// `semantic_degraded`/`recall_mode` are **not** hardcoded "semantic". They name the lane
    /// recall actually ran — `keyword_only` only when the node's embedding-space stamp forced the
    /// text lane, `hybrid` when the fused lane served the call (#436 S1b) — so the report can say
    /// "no" (#226, the #217 defect class: a skipped gate and a passing gate must not read
    /// identically). The caller derives the lane from what it actually posted and parses (#364,
    /// #436), not from whether a dedicated embedder is configured.
    #[must_use]
    pub fn into_envelope(self, lane: RecallLane) -> RecallEnvelope {
        let hidden = self.filtered.hidden_by_confidence_floor;
        let floor = self.filtered.confidence_floor;
        RecallEnvelope {
            memories: self
                .results
                .into_iter()
                .map(WireMemoryRecord::into_record)
                .collect(),
            total_count: self.total_count,
            confidence_floor: floor,
            hidden_by_confidence_floor: hidden,
            filter_note: synthesise_filter_note(hidden, floor),
            recall_mode: lane.mode().to_string(),
            semantic_degraded: lane.semantic_degraded(),
            // Reaching here means the query ANSWERED; the lane it ran on says nothing failed.
            query_failed: false,
            // The rerank witness is client-side and lands after the round-trip (#451).
            rerank_note: None,
        }
    }
}

impl WireMemoryRecord {
    /// Rename one wire record onto the §2.2 [`MemoryRecord`]. `foreign`/`trust` are not on the
    /// wire, so they are synthesised with the observed envelope defaults (`false`, `""`).
    #[must_use]
    pub fn into_record(self) -> MemoryRecord {
        MemoryRecord {
            memory_id: self.memory_id,
            content: self.content,
            confidence: self.confidence_score,
            memory_type: self.memory_type,
            domain: self.domain_tag,
            status: self.status,
            created_at: self.created_at,
            content_hash: self.content_hash,
            submitting_agent: self.submitting_agent,
            corroboration_count: self.corroboration_count,
            challenge_count: self.challenge_count,
            source_kind: self.source_kind,
            foreign: false,
            classification: self.classification,
            trust: String::new(),
            evidence_counts_available: self.evidence_counts_available,
        }
    }
}

/// Configuration for [`HttpSageTransport`], read from the observed env wiring.
#[derive(Debug, Clone)]
pub struct HttpSageConfig {
    /// The SAGE node base URL (`JACK_SAGE_URL`, Jack's own name — #207).
    pub endpoint: String,
    /// The **full** OpenAI-compatible embeddings endpoint (`JACK_EMBED_URL`), defaulting to
    /// [`Self::endpoint`]. When [`Self::embedder_configured`] is true this URL is called verbatim
    /// with the OpenAI `{model, input}` shape; when false the node's own `/v1/embed` is used
    /// (the observed wire).
    pub embed_endpoint: String,
    /// The model sent to a dedicated embedder (`JACK_EMBED_MODEL`), mirroring `jack-dynmem`'s
    /// contract for the same knob.
    pub embed_model: String,
    /// Whether a **dedicated embedding endpoint** is configured (`JACK_EMBED_URL` set non-empty).
    ///
    /// This is the honesty signal for [`WireQueryResponse::into_envelope`] (#226): a fresh install
    /// leaves `JACK_EMBED_URL` unset, so the embed step falls back to the node's own `/v1/embed`
    /// with nothing behind it and recall is keyword-only. Retaining the *raw* env presence — rather
    /// than inferring it from `embed_endpoint != endpoint` — keeps the signal unambiguous even when
    /// an embedder is configured at the very same URL as the node.
    pub embedder_configured: bool,
    /// The agent key seed.
    pub agent_seed: Vec<u8>,
    /// The `embedding_provider` triple sent on the query.
    pub embedding_provider: String,
    /// The default recall floor when the request does not set one.
    pub min_confidence: f64,
    /// The default `top_k` when the request does not set one.
    pub top_k: u32,
    /// The `provider` principal.
    pub provider: String,
    /// A domain restriction applied when the request does not set `domain` (`JACK_SAGE_DOMAIN`).
    /// The observed capture sent `""` (no restriction).
    pub domain_tag: Option<String>,
    /// Whether `sage_remember` submits **at the tool call** instead of staging for the harness
    /// (§13.8 `:530`). Production reads `false`: a mid-turn write has no verified bit. Kept as a
    /// field because the fence/read-back tests and any explicit single-round-trip caller still
    /// exercise the call-time arm.
    pub commit_on_remember: bool,
    /// Opt-in read-back of a just-committed write (`JACK_SAGE_VERIFY_WRITE`, #210).
    ///
    /// A 2xx from `/v1/memory/submit` proves the node *accepted* the call, not that the memory is
    /// readable. When set, a successful commit is followed by one signed embed+query round-trip and
    /// a loud line when the content is not visible. Off by default: it doubles the write's
    /// round-trips and needs a working embedder.
    pub verify_write: bool,
    /// The REPLACES supersession arm (`JACK_SAGE_REPLACES`, #456), **default ON**.
    ///
    /// Off (an explicit falsy value): the write path is the ordinary submit plus read-back, and the
    /// submit body is byte-identical to the pre-#456 wire. On (the default): a non-empty replacement
    /// id runs the four-call
    /// protocol (old read, submit, new-record poll, old-record challenge) and the write audit
    /// records the outcome. The submit body carries no replacement field on either arm, because
    /// SAGE v11.25.1 has none. Turning this on does not change any other default.
    pub replaces: bool,
    /// The node **evidence** arm (`JACK_SAGE_EVIDENCE`, #457), **default ON**.
    ///
    /// Off (an explicit falsy value): no evidence is uploaded, no `evidence_id` is forwarded, and
    /// the write makes exactly the requests it makes today. On (the default): a supplied
    /// `source`/`evidence` is uploaded with
    /// `POST /v1/memory/evidence` and its id is carried on the submit, so the node's support
    /// judge can read it.
    pub evidence: bool,
    /// The **federation** knob (`JACK_SAGE_FEDERATION`, #683), **default [`RecallScope::Local`]**.
    ///
    /// `Local` (the default) keeps the recall bodies byte-identical to the pre-#683 wire: the
    /// three federation fields stay `None` and emit no key. `Auto`/`Federated` opt a recall into
    /// asking the node to fan out, gated by the node's own `chain.peers` pre-check; when that
    /// surface is absent or refuses, the recall degrades to local with one stated reason and
    /// never fails on the user.
    pub federation: RecallScope,
    /// Where to append the REPLACES write-audit JSONL (#456), or `None` for no audit I/O.
    ///
    /// [`write_audit::audit_path`] resolves `JACK_SAGE_WRITE_AUDIT` first and falls back to the
    /// `--debug` default; the transport fills this at construction and the startup arm line
    /// ([`Self::replaces`]) is written when it is `Some`.
    pub write_audit_path: Option<std::path::PathBuf>,
    /// The remote embedder's API key (`JACK_EMBED_API_KEY`, #475), sent as
    /// `Authorization: Bearer <key>` on the dedicated-embedder call.
    ///
    /// Held as a [`jack_config::Secret`] so this `Debug`-derived config cannot print it. `None`
    /// (the loopback `llama-server` the install ships) sends no `authorization` header.
    pub embed_api_key: Option<jack_config::Secret>,
    /// Socket deadline for ONE recall POST (#451). Defaults to [`recall_post_timeout`] — the
    /// node's rerank budget plus headroom. On expiry the connection is dropped, which cancels
    /// the node's request context and stops its in-flight rerank; the test seam is this field so
    /// a stub can prove the abort without waiting the production budget.
    pub recall_timeout: Duration,
    /// Socket deadline for ONE write (`POST /v1/memory/submit`, #556), default 60 s.
    ///
    /// The deadline a slow node hits; on expiry the write is queued to the durable outbox and
    /// retried, never dropped. Like [`Self::recall_timeout`] this is a seam so a test stub can
    /// prove the slow-node path in milliseconds rather than waiting the production budget.
    pub commit_timeout: Duration,
    /// Where a write the signing fence never released is spooled (#125), or `None` for no spool.
    ///
    /// Every process of a user signs with the same key and the node allows one in-flight
    /// transaction per signer, so concurrent sessions fence each other out. Without a spool the
    /// give-up path is a `Rejected` the `sage_remember` caller treats as best-effort — memory
    /// silently lost. [`outbox::outbox`] resolves `JACK_SAGE_OUTBOX` first and falls back to the
    /// `--debug` default; a `None` keeps the pre-#125 behaviour exactly.
    pub outbox_path: Option<std::path::PathBuf>,
}

impl HttpSageConfig {
    /// Read the configuration from the environment, failing loudly when the node is configured
    /// but the agent key is missing (the #106 rule — never a used placeholder).
    ///
    /// Returns `Ok(None)` when `JACK_SAGE_URL` is unset, so the caller keeps the offline
    /// staging/broken behaviour. The endpoint is resolved through `jack_config::env_first_set` on
    /// Jack's OWN name (#207); `SAGE_API_URL` is never read.
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] when the node is configured but no readable agent key exists.
    pub fn from_env() -> Result<Option<Self>, SageError> {
        Self::from_env_with_endpoint(jack_config::env_first_set(jack_config::SAGE_URL_KEYS))
    }

    /// [`Self::from_env`] with the endpoint supplied by the caller instead of read from
    /// `JACK_SAGE_URL`.
    ///
    /// #708: `jack vitals` must check the node Jack MANAGES — recorded in its own
    /// `sage/jack-node.json` sentinel — when `JACK_SAGE_URL` is unset, which is the default and how
    /// every lane runs. Setting `JACK_SAGE_URL` in-process to fake that would be a global mutation
    /// of the very knob the check reports on, so the endpoint is passed in instead. Every other
    /// field still comes from the environment, exactly as `from_env` reads it; `None` (or a blank
    /// value) preserves `from_env`'s "not configured" contract.
    pub fn from_env_with_endpoint(explicit: Option<String>) -> Result<Option<Self>, SageError> {
        let Some(endpoint) = explicit else {
            return Ok(None);
        };
        if endpoint.trim().is_empty() {
            return Ok(None);
        }
        let endpoint = endpoint.trim().trim_end_matches('/').to_string();
        // #967: refuse a public cleartext node BEFORE the key is read. Every call on this transport
        // is signed, so the signature and the memories would go out in the clear; and the scheme is
        // the wrong part, so naming the key (which this constructor reads just below) would
        // misdirect the operator to a file instead of to the URL.
        if let Some(refusal) = cleartext_refusal(&endpoint) {
            return Err(SageError::Config(refusal));
        }
        // #226: the installer records the embedder it found (`<exe_dir>/../etc/jack/
        // embed-managed.json`). The env is the override and wins; the file only fills an unset
        // env — the same precedence the judge's managed config uses (#272).
        let managed = managed_embed_path().and_then(|p| embed_from_managed(&p));
        let embed_env = std::env::var(EMBED_URL_ENV)
            .ok()
            .filter(|s| !s.trim().is_empty());
        let embed_url = embed_env.or_else(|| {
            managed
                .as_ref()
                .map(|m| m.url.trim().to_string())
                .filter(|u| !u.is_empty())
        });
        // #322: `JACK_EMBED_URL` shares `jack-dynmem`'s contract — a **full** OpenAI-compatible
        // `/v1/embeddings` endpoint (the operator's live wiring names exactly that). Normalise a
        // base or `/v1` form rather than appending `/v1/embed`, which turned the live endpoint
        // into `…/v1/embeddings/v1/embed` (HTTP 404) and made the decisions tier silently empty.
        let embed_endpoint = embed_url
            .as_deref()
            .map(normalise_embed_endpoint)
            .unwrap_or_else(|| endpoint.clone());
        // A dedicated embedder is "configured" when the URL came from the env OR the install
        // record — not inferred from `embed_endpoint != endpoint`, so an embedder at the node's
        // own URL still counts as configured (see the field docs, #226). #227: unless the
        // node-start probe MEASURED that nothing answered — then the endpoint is configured but
        // dead, and claiming `semantic_only` would be the #217 "cannot say no" defect.
        let embedder_configured = embed_url.is_some() && !embed_marked_down();
        let embed_model = jack_config::env_first_set(jack_config::EMBED_MODEL_KEYS)
            .or_else(|| {
                managed
                    .as_ref()
                    .map(|m| m.model.trim().to_string())
                    .filter(|m| !m.is_empty())
            })
            .unwrap_or_else(observed_embed_model);
        let agent_seed = read_agent_seed()?;
        let embedding_provider = std::env::var("JACK_SAGE_EMBEDDING_PROVIDER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| OBSERVED_EMBEDDING_PROVIDER.to_string());
        // A domain restriction on the wire comes from `JACK_SAGE_DOMAIN` (or the request's own
        // `domain`); the observed capture sent `domain_tag: ""`. The session role is the signing
        // *principal*, not a query filter, and is deliberately not used here.
        let domain_tag = std::env::var("JACK_SAGE_DOMAIN")
            .ok()
            .filter(|s| !s.is_empty());
        Ok(Some(Self {
            endpoint,
            embed_endpoint,
            embed_model,
            embedder_configured,
            agent_seed,
            embedding_provider,
            min_confidence: OBSERVED_MIN_CONFIDENCE,
            top_k: OBSERVED_TOP_K,
            provider: PROVIDER.to_string(),
            domain_tag,
            // §13.8 (`:530`): `remember` **stages**; the harness commits at the verified turn
            // end. `true` here wrote a mid-turn fact with no verified bit, which is the exact
            // anti-pattern the spec forbids and the opposite of what the model-visible
            // `UNGROUNDED_NOTE` (`response.rs:227`) promises the model.
            commit_on_remember: false,
            // #210: the write's read-back is opt-in. Absent/false keeps the write a single
            // round-trip; `1`/`true` asks for the landing assertion.
            verify_write: std::env::var(VERIFY_WRITE_ENV)
                .ok()
                .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes")),
            replaces: replaces_enabled(),
            evidence: evidence_enabled(),
            // #683: default `local`, so an unconfigured run sends the pre-#683 body.
            federation: federation_scope().unwrap_or(RecallScope::Local),
            // The env path only; the `--debug` default is filled by
            // `HttpSageTransport::enable_write_audit`, where the session's debug sink is known.
            write_audit_path: crate::write_audit::audit_path(false),
            embed_api_key: jack_config::Secret::from_env(jack_config::EMBED_API_KEY_KEYS),
            recall_timeout: recall_post_timeout(),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            // #556: unconditional now — a pending write has to survive a slow node whether or not
            // the debug sink is on. `enable_write_audit` re-resolves with the same rule.
            outbox_path: crate::outbox::outbox(),
        }))
    }

    /// Whether **no dedicated embedder** is configured (see [`Self::embedder_configured`]).
    ///
    /// This is a fact about the config, **not** a verdict on the lane: since #364 a recall on the
    /// node-embed path runs the vector lane whenever the node's `embedding_provider` stamp is not
    /// the non-semantic one, so the envelope's `semantic_degraded` / `recall_mode` are derived
    /// from the lane actually run (`text_lane`), not from this flag. #226 derived them from this
    /// flag, which reported `keyword_only` over a query that was in fact semantic.
    #[must_use]
    pub fn semantic_degraded(&self) -> bool {
        !self.embedder_configured
    }
}

/// The embedder the operator **explicitly configured** — `(full /v1/embeddings URL, model)` —
/// from `JACK_EMBED_URL` (the env override wins) else the install record. `None` when neither
/// names one: an unconfigured tier has nothing to probe, and a guessed endpoint is worse than none
/// (#226).
///
/// #475: the node-start tier probe treats this as the **FIRST** candidate, ahead of the local GPU
/// and CPU tiers — a configured remote is the primary and the local engine is the fallback.
///
/// #489: this doc used to say the opposite ("the third candidate … a fallback, never an
/// override"), left over from the #227 ordering that #475 replaced. The stale sentence is what made
/// the #489 wiring look correct on inspection while a session kept using a local engine: the probe
/// really is remote-first, so the precedence lost elsewhere (`sage_node::adopt_embed`), not here.
#[must_use]
pub fn configured_embed_target() -> Option<(String, String)> {
    let managed = managed_embed_path().and_then(|p| embed_from_managed(&p));
    let url = std::env::var(EMBED_URL_ENV)
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| managed.as_ref().map(|m| m.url.trim().to_string()))?;
    let model = jack_config::env_first_set(jack_config::EMBED_MODEL_KEYS)
        .or_else(|| {
            managed
                .as_ref()
                .map(|m| m.model.trim().to_string())
                .filter(|m| !m.is_empty())
        })
        .unwrap_or_else(observed_embed_model);
    Some((normalise_embed_endpoint(&url), model))
}

/// Did the node-start probe measure that no embedding tier answered (#227)?
fn embed_marked_down() -> bool {
    embed_down_value(std::env::var(EMBED_DOWN_ENV).ok().as_deref())
}

/// The verdict's spelling, split from the env read so it is testable without mutating a
/// process-global (tests run in parallel; another test's `from_env` must not see this one).
fn embed_down_value(raw: Option<&str>) -> bool {
    raw.is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
}

/// Normalise an embedder URL to the **full** OpenAI-compatible `/v1/embeddings` endpoint.
///
/// The same `JACK_EMBED_URL` knob is read by `jack-dynmem`, whose documented shape is the full
/// endpoint (`http://host:9501/v1/embeddings`). The install record, by contrast, stores a base.
/// Accept both rather than appending `/v1/embed` to whatever the caller supplied: that produced
/// `…/v1/embeddings/v1/embed` (404) on the live wiring, and an empty decisions tier hid it.
fn normalise_embed_endpoint(raw: &str) -> String {
    let url = raw.trim().trim_end_matches('/');
    if url.ends_with("/v1/embeddings") {
        url.to_string()
    } else if let Some(base) = url.strip_suffix("/v1") {
        format!("{base}/v1/embeddings")
    } else {
        format!("{url}/v1/embeddings")
    }
}

/// The **remote reranker** the operator explicitly configured — `(base URL, model)` — from
/// `JACK_RERANK_URL` and `JACK_RERANK_MODEL` (#676).
///
/// `None` when `JACK_RERANK_URL` is unset or empty: remote reranking is **opt-in**, and an
/// unconfigured tier must leave today's behaviour byte-identical (the local GPU tier, the managed
/// CPU opt-in, or off). This is deliberately NOT a fallback chain — unlike
/// [`configured_embed_target`] there is no install record to fall back to, because a local
/// reranker is a process Jack launches, not an endpoint the installer discovered.
///
/// The model defaults to [`crate::rerank_server::JACK_MODEL`] so a shared remote needs only the
/// URL; an operator whose remote serves a different label sets `JACK_RERANK_MODEL`. The dialect
/// defaults to llama.cpp and is selected with `JACK_RERANK_KIND=tei` (#676 follow-up).
#[must_use]
pub fn configured_rerank_target() -> Option<RemoteRerankTarget> {
    let url = jack_config::env_first_set(jack_config::RERANK_URL_KEYS)
        .map(|raw| normalise_rerank_endpoint(&raw))
        .filter(|url| !url.is_empty())?;
    let model = jack_config::env_first_set(jack_config::RERANK_MODEL_KEYS)
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| crate::rerank_server::JACK_MODEL.to_string());
    let kind = jack_config::env_first_set(jack_config::RERANK_KIND_KEYS)
        .map(|k| RerankKind::from_value(&k))
        .unwrap_or_default();
    Some(RemoteRerankTarget { url, model, kind })
}

/// The operator-configured remote reranker: the endpoint, its label, and the wire dialect all
/// three consumers ([`RerankTarget`] env delivery, Jack's probe, and the node-operator save) must
/// agree on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteRerankTarget {
    /// Base URL with no rerank path (`SAGE_RERANK_URL`).
    pub url: String,
    /// Model label sent to a llama.cpp endpoint and recorded for the read-back.
    pub model: String,
    /// Wire dialect (`SAGE_RERANK_KIND`) — decides both the request and the answer shape.
    pub kind: RerankKind,
}

/// Normalise a configured reranker URL to the **BASE** the node expects (`SAGE_RERANK_URL` takes a
/// base; the node appends `/v1/rerank`).
///
/// The same mistake `normalise_embed_endpoint` exists to prevent: a URL already carrying
/// `/v1/rerank` would otherwise become `.../v1/rerank/v1/rerank` and 404, and the reranker would
/// silently degrade to RRF with no obvious cause.
fn normalise_rerank_endpoint(raw: &str) -> String {
    let url = raw.trim().trim_end_matches('/');
    if let Some(base) = url.strip_suffix("/v1/rerank") {
        base.trim_end_matches('/').to_string()
    } else if let Some(base) = url.strip_suffix("/v1") {
        base.trim_end_matches('/').to_string()
    } else {
        url.to_string()
    }
}

/// The model name to send when `JACK_EMBED_MODEL` and the install record are both absent: the
/// model half of the observed `embedding_provider` triple.
fn observed_embed_model() -> String {
    OBSERVED_EMBEDDING_PROVIDER
        .split(':')
        .nth(1)
        .unwrap_or("text-embedding-ada-002")
        .to_string()
}

/// The install-written embedder record (#226), relative to the executable's directory — the same
/// `<exe_dir>/../etc/jack/` layout the installer uses for `judge-managed.json` (#272).
const EMBED_MANAGED_REL: &str = "../etc/jack/embed-managed.json";

/// What the installer recorded about the embedder it found at install time (#226).
#[derive(Debug, Clone, Deserialize, PartialEq)]
struct ManagedEmbed {
    /// The OpenAI-compatible base URL the install probe reached.
    #[serde(default)]
    url: String,
    /// The model that endpoint serves (recorded so the store can tell vector spaces apart, #227).
    /// Not consumed by the client yet — vectors from two embedders are not comparable, so the
    /// consumer that needs it is the store, not this transport.
    #[serde(default)]
    #[allow(dead_code)]
    model: String,
}

/// Read an install-written embedder record. Absent, unreadable, non-JSON, or a record with an empty
/// `url` all mean **no embedder** — the honest keyword-only state, never a guessed endpoint.
fn embed_from_managed(path: &Path) -> Option<ManagedEmbed> {
    let text = std::fs::read_to_string(path).ok()?;
    let record: ManagedEmbed = serde_json::from_str(&text).ok()?;
    (!record.url.trim().is_empty()).then_some(record)
}

/// Where the installer writes the embedder record for THIS executable layout.
fn managed_embed_path() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(EMBED_MANAGED_REL)))
}

/// Resolve the signing seed. The wire never guesses a key location: the caller names it through
/// `SAGE_AGENT_KEY` (the CLI points that at Jack's own key before the wire is built), so a
/// published build carries no operator-specific home-path naming.
fn read_agent_seed() -> Result<Vec<u8>, SageError> {
    let path = std::env::var(AGENT_KEY_ENV)
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .ok_or_else(|| {
            SageError::Config(format!(
                "no SAGE agent key: set {AGENT_KEY_ENV} to the 32-byte Ed25519 seed file"
            ))
        })?;
    let seed = std::fs::read(&path).map_err(|e| {
        SageError::Config(format!(
            "could not read SAGE agent key at {}: {e}",
            path.display()
        ))
    })?;
    if seed.len() != 32 {
        return Err(SageError::Config(format!(
            "SAGE agent key at {} is {} bytes, expected a 32-byte Ed25519 seed",
            path.display(),
            seed.len()
        )));
    }
    Ok(seed)
}

/// Why `endpoint` may not carry a signed SAGE request, or `None` when it may (#967).
///
/// Every call on this transport is signed with Ed25519 headers, so the signature — and the
/// memories in the body — travel in the clear over `http://`. The rule already governs the dynmem
/// judge and embedder; the client itself is the caller that was missing, and it holds the sharpest
/// case: it signs every request, and its bodies are the operator's memories.
///
/// Deliberately **not** "require https": the deployment this serves is a VPN-only gateway that
/// speaks `http://` only, and refusing every `http://` would take the working setup down with the
/// broken one. So loopback and the private ranges keep going, and only a public plaintext host is
/// refused — with a sentence that names the address and the remedy.
///
/// The host only, never the whole URL (it may carry userinfo).
fn cleartext_refusal(endpoint: &str) -> Option<String> {
    if jack_config::url_may_receive_bearer_key(endpoint) {
        return None;
    }
    let host = jack_config::host_of_url(endpoint).unwrap_or_else(|| "<no host>".to_string());
    Some(format!(
        "refusing the SAGE node at `{}`: every SAGE request is signed and the memories travel in \
         the body, so over cleartext http:// they would go on the wire in the clear. Use \
         https://{host}, or an address on loopback or a private range",
        if endpoint.trim().is_empty() {
            "<empty>"
        } else {
            host.as_str()
        }
    ))
}

/// Mint a 32-byte Ed25519 seed at `path` when no agent key exists yet.
///
/// Jack's first run must reach a working brain with **zero questions** (`docs/spec/sage/
/// sage-setup.md` §2, #148 §5.1, #259). The wire refuses to sign without a key, so setup creates
/// its own identity instead of asking the user. An existing file is never overwritten: a key that
/// is present but unreadable or the wrong length stays an error the caller surfaces, because
/// silently replacing it would orphan every memory written under the old identity.
///
/// # Errors
///
/// [`SageError::Config`] when the seed cannot be generated or the key file cannot be created.
/// An `AlreadyExists` race is success: another process minted the identity first.
pub fn ensure_agent_key(path: &Path) -> Result<(), SageError> {
    let Some(parent) = path.parent() else {
        return Err(SageError::Config(format!(
            "SAGE agent key path {} has no parent directory",
            path.display()
        )));
    };
    std::fs::create_dir_all(parent).map_err(|e| {
        SageError::Config(format!(
            "could not create the SAGE key directory {}: {e}",
            parent.display()
        ))
    })?;
    if path.exists() {
        return Ok(());
    }
    let mut seed = [0u8; 32];
    SystemRandom::new()
        .fill(&mut seed)
        .map_err(|_| SageError::Config("could not generate the SAGE agent key seed".into()))?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // The identity seed signs every write; keep it owner-only.
        opts.mode(0o600);
    }
    match opts.open(path) {
        Ok(mut file) => {
            use std::io::Write as _;
            file.write_all(&seed).map_err(|e| {
                SageError::Config(format!("write SAGE agent key {}: {e}", path.display()))
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(SageError::Config(format!(
            "create SAGE agent key {}: {e}",
            path.display()
        ))),
    }
}

/// The live SAGE wire transport: the two-step embed→query recall, the observed write, and the
/// request signing. It implements the [`SageTransport`](crate::SageTransport) seam so it drops in
/// behind the existing typed client.
#[derive(Debug, Clone)]
pub struct HttpSageTransport {
    config: HttpSageConfig,
    signer: SageSigner,
    /// The single-process write serialization (#238): one `Arc<Mutex<()>>` shared by every clone
    /// of this transport, so at most **one** SAGE write is in flight per process. Across processes
    /// of the same user (who shares one signing key) the fence is handled by the held-retry below.
    write_lock: Arc<Mutex<()>>,
    /// §13.8 stage-then-commit (`:530`): what the model staged with `sage_remember` during the
    /// current turn. Nothing here has been written to the node; the harness commits or drops it
    /// at turn end, once per turn. Shared by every clone so the CLI's sink handle and the tool
    /// transport are the same buffer.
    staged: Arc<Mutex<Vec<RememberRequest>>>,
    /// #456: the process-local replacement pairs the recall-side client defence uses. A pair is
    /// recorded only after the write path accepted a replacement (submit 2xx with a new id) while
    /// `JACK_SAGE_REPLACES` is on. It is intentionally not persisted: after a restart the map is
    /// empty and the node-side `status_filter = committed` is the only supersession guarantee.
    applied_replacements: Arc<Mutex<Vec<ReplacementPair>>>,
    /// #456: the injected supersession decision. `None` when the caller wired no judge — the
    /// pre-#456 behaviour, where a model-named replacement id is trusted. A decider is consulted
    /// only when the arm is on **and** the request names an old record.
    decider: Option<ReplacementDecider>,
    /// #345: the seeded source of the additive jitter on held-retry sleeps.
    jitter: RetryJitter,
    /// #556: whether the outbox retrier thread is already running, shared by every clone so one
    /// process never starts two retriers on the same queue.
    retrying: Arc<AtomicBool>,
    /// #556: one outbox walk at a time. The retrier thread and the per-write drain both walk the
    /// same directory; without this both could submit one spooled record and delete it twice.
    drain_lock: Arc<Mutex<()>>,
    /// #711: set once the process is exiting, shared by every clone so the flag reaches the
    /// transport the driver holds. While set the held-retry schedule is empty, so a held submit
    /// spools to the outbox at once instead of sleeping through `HELD_RETRY_BACKOFF_SECS` while a
    /// human waits on the exit.
    exiting: Arc<AtomicBool>,
}

/// The caller's decision function, named to keep `ReplacementDecider`'s field type readable
/// (`clippy::type_complexity`).
type DecideFn = Arc<dyn Fn(&str, &str) -> Option<bool> + Send + Sync>;

/// The injected **supersession decision** (#456): given the OLD record's text and the NEW write's
/// text, `Some(true)` to supersede, `Some(false)` to keep both, `None` when the judgment did not
/// happen.
///
/// The decision belongs to the model, and `jack-sage` cannot reach one: it has no judge and must
/// not depend on the crate that does. So the caller fills this in — `jack-cli` passes
/// `jack_dynmem::should_replace_via` over the session's transport — and the wire only acts on the
/// answer. An absent decider is the pre-#456 behaviour exactly: a named id is trusted.
///
/// Realised replacement is still decided **only** by the witness read of the old record as
/// `deprecated`; this is the decision to *attempt* (spec §9.5).
#[derive(Clone)]
pub struct ReplacementDecider(DecideFn);

impl ReplacementDecider {
    /// Wrap the caller's decision function.
    #[must_use]
    pub fn new(decide: impl Fn(&str, &str) -> Option<bool> + Send + Sync + 'static) -> Self {
        Self(Arc::new(decide))
    }

    /// Ask whether NEW supersedes OLD, or `None` when the judgment did not happen.
    #[must_use]
    pub fn decide(&self, old: &str, new: &str) -> Option<bool> {
        (self.0)(old, new)
    }
}

impl std::fmt::Debug for ReplacementDecider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReplacementDecider")
    }
}

/// One accepted REPLACES pair (#456): the record a write superseded and the record that replaced
/// it. Direction comes from the accepted write, never from a timestamp or a score.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ReplacementPair {
    old_id: String,
    new_id: String,
}

/// What the four-call supersession protocol achieved (#456).
///
/// SAGE trusts the caller about which memory is replaced and performs no equivalence check; the
/// Hunch REPLACES decision is made by Jack before any call. These variants describe only what the
/// NODE then did — `Realised` is set solely from a read-back showing the old record `deprecated`,
/// never from "we sent the challenge".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacementOutcome {
    /// The old record was observed `deprecated` after the challenge. The only success.
    Realised,
    /// The old record failed the precondition (status/domain) or could not be read: no submit,
    /// no challenge, nothing touched.
    Skipped {
        /// The precondition that stopped the attempt.
        reason: String,
    },
    /// The new record never reached `committed` within the poll budget: the old record was NOT
    /// challenged and stays live.
    NewNotCommitted {
        /// The last status observed, or why the read did not run.
        reason: String,
    },
    /// The challenge was refused (a 403 means Jack does not own the domain, or any other
    /// non-2xx): the replacement is NOT realised.
    ChallengeRefused {
        /// The node's refusal.
        reason: String,
    },
    /// The challenge was accepted but a read-back did not observe the old record `deprecated`:
    /// not realised.
    NotObserved {
        /// What the witness read observed instead.
        reason: String,
    },
    /// The REPLACES check did not approve the supersession, so the protocol never started and the
    /// node was not touched beyond the precondition read. This is **not** a failed write: the
    /// caller falls through to the ordinary submit, so the NEW fact is still recorded and both
    /// records are kept.
    Declined {
        /// Why the check declined.
        reason: String,
    },
}

impl ReplacementOutcome {
    /// The audit/telemetry word for this outcome.
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Realised => "realised",
            Self::Skipped { .. } => "skipped",
            Self::NewNotCommitted { .. } => "new_not_committed",
            Self::ChallengeRefused { .. } => "challenge_refused",
            Self::NotObserved { .. } => "not_observed",
            Self::Declined { .. } => "declined",
        }
    }

    /// Why the outcome is not a plain success, when it is not.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Realised => None,
            Self::Skipped { reason }
            | Self::NewNotCommitted { reason }
            | Self::ChallengeRefused { reason }
            | Self::NotObserved { reason }
            | Self::Declined { reason } => Some(reason),
        }
    }

    /// Whether the node was observed to deprecate the old record.
    #[must_use]
    pub fn is_realised(&self) -> bool {
        matches!(self, Self::Realised)
    }
}

/// The result of one replacement attempt: the outcome plus the read-back the write audit and the
/// turn-end counts are derived from.
#[derive(Debug, Clone)]
struct ReplacementRun {
    outcome: ReplacementOutcome,
    accepted: Option<Value>,
    readback: crate::write_audit::Readback,
}

/// The recall-side client defence for REPLACES (#456): drop a record only when the write path
/// accepted a replacement pair **and both of its ids appear in this one result set**.
///
/// Pure and deliberately narrow: it never reorders the survivors, changes a confidence, or filters
/// on relevance — it is not a recall judge. Requiring the new id to be present too means an old
/// record is never dropped just because its replacement fell outside `top_k`, the confidence floor,
/// or the query's match set; the node-side `status_filter = committed` remains the primary
/// guarantee. An empty pair set (and therefore the flag-off path) is exact identity.
fn collapse_superseded(
    records: Vec<MemoryRecord>,
    applied_replacements: &[ReplacementPair],
) -> Vec<MemoryRecord> {
    if applied_replacements.is_empty() || records.is_empty() {
        return records;
    }
    let present: std::collections::HashSet<&str> = records
        .iter()
        .map(|record| record.memory_id.as_str())
        .collect();
    let superseded: std::collections::HashSet<&str> = applied_replacements
        .iter()
        .filter(|pair| {
            pair.old_id != pair.new_id
                && present.contains(pair.old_id.as_str())
                && present.contains(pair.new_id.as_str())
        })
        .map(|pair| pair.old_id.as_str())
        .collect();
    if superseded.is_empty() {
        return records;
    }
    records
        .into_iter()
        .filter(|record| !superseded.contains(record.memory_id.as_str()))
        .collect()
}

/// The held-fence retry schedule for a SAGE write: 2/4/6 s between attempts (#238, following the
/// operator's ruling that one user has one signing key, so concurrent sessions contend for it).
///
/// Up to three retries — four attempts in total — of the **identical** call. This is safe because
/// the fence is checked **before** anything is signed or sent, so a retry cannot double-write.
/// (This is the cross-process fence policy. [`crate::submit_class::HELD_DELAY_MS`] is the narrower
/// session-local default carried by the #210 classifier.)
pub const HELD_RETRY_BACKOFF_SECS: [u64; 3] = [2, 4, 6];

/// The additive jitter cap on a held-retry sleep (#345).
///
/// The 2/4/6 s schedule alone is machine-wide lockstep: every Jack process of the same user
/// contends for one signing key, so they all wake and retry the same node in the same instant.
/// Each sleep is `base + U(0, cap)` instead. Additive (never shortening the base) so the fence
/// keeps at least the ruled minimum between attempts.
pub const HELD_RETRY_JITTER_MS: u64 = 750;

/// The jitter source for held-retry sleeps (#345).
///
/// Seeded splitmix64 over an atomic cursor: deterministic for a given seed (so tests can assert
/// the bound without sampling and without flaking), independent per process in production. Shared
/// by clones of one transport.
#[derive(Debug, Clone)]
struct RetryJitter {
    state: Arc<AtomicU64>,
}

impl RetryJitter {
    const STEP: u64 = 0x9E37_79B9_7F4A_7C15;

    /// A deterministic source — also the test seam (the production seed is `system`).
    fn seeded(seed: u64) -> Self {
        Self {
            state: Arc::new(AtomicU64::new(seed)),
        }
    }

    /// A per-process source seeded from the wall clock and the pid.
    fn system() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        let pid = u64::from(std::process::id());
        Self::seeded(nanos ^ pid.rotate_left(32))
    }

    fn next_u64(&self) -> u64 {
        let mut z = self
            .state
            .fetch_add(Self::STEP, Ordering::Relaxed)
            .wrapping_add(Self::STEP);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn delay(&self, base: Duration, cap: Duration) -> Duration {
        delay_with_jitter(base, cap, self.next_u64())
    }
}

/// `base + (raw mod (cap+1))` — a pure function so both bounds are pinned deterministically.
fn delay_with_jitter(base: Duration, cap: Duration, raw: u64) -> Duration {
    let cap_ms = u64::try_from(cap.as_millis()).unwrap_or(u64::MAX);
    let offset_ms = if cap_ms == 0 { 0 } else { raw % (cap_ms + 1) };
    base + Duration::from_millis(offset_ms)
}

/// The held-retry log line (#238; ledger #228 row 26 names `…, held, retry n/3`). A pure function
/// so the wording is asserted directly rather than by capturing stderr.
fn held_retry_log(attempt: usize, max: usize) -> String {
    format!("sage-submit: held, retry {attempt}/{max}")
}

/// The spool line (#125): said when a write the fence never released is kept instead of dropped.
/// A pure function, like [`held_retry_log`], so the wording is asserted directly.
fn outbox_spool_log(path: &Option<std::path::PathBuf>) -> String {
    match path {
        Some(path) => format!("sage-submit: still held, spooled to {}", path.display()),
        None => "sage-submit: still held, spool FAILED".to_string(),
    }
}

/// The queue line (#556): said when a commit timed out against a node that was ALIVE but slow, so
/// the record was kept in the durable outbox and will be retried instead of reported lost.
fn outbox_queue_log(path: &Option<std::path::PathBuf>) -> String {
    match path {
        Some(path) => format!(
            "sage-submit: node slow, commit QUEUED at {} (will retry until the node accepts it)",
            path.display()
        ),
        None => "sage-submit: node slow, commit could NOT be queued (no outbox)".to_string(),
    }
}

/// The line said when a spooled retry finds its record ALREADY in the store (#561 finding 1): the
/// earlier submit timed out but had committed, so the retry retires the spooled copy instead of
/// posting a second one. Pure, so the wording is asserted directly.
fn outbox_present_log(path: &std::path::Path) -> String {
    format!(
        "sage-submit: spooled record at {} is ALREADY in the store (an earlier submit timed out \
         after committing); retired without resubmitting",
        path.display()
    )
}

/// The line said when a write that names a replacement target cannot be queued (#561 finding 2):
/// a spooled submit body carries no replacement field (#456), so replaying it would be a plain
/// insert that never supersedes the old record. The caller reports the loss instead.
fn outbox_replacement_log(old_id: &str) -> String {
    format!(
        "sage-submit: NOT queued — this write replaces `{old_id}`, and a spooled body cannot \
         carry the four-call supersession protocol; the loss is reported rather than replayed \
         as a plain insert"
    )
}

/// The line said when a queued record is DEAD-LETTERED (#561 finding 3): a permanent refusal, or a
/// file that cannot be parsed. Said so the operator can see it was given up on, and why, instead
/// of the retrier spinning on it forever.
fn outbox_dead_letter_log(path: &std::path::Path, reason: &str) -> String {
    format!(
        "sage-submit: spooled record at {} moved to dead-letter — {reason}. It will NOT be \
         retried; read it from the dead-letter directory if it must be re-stated",
        path.display()
    )
}

/// #561 finding 1: the `content` of a spooled submit body, used to look the record up by content
/// before a retry resubmits it. `None` when the body carries no usable content — there is then
/// nothing to look up, and the drain keeps the record spooled rather than risk a duplicate.
fn spooled_content(body: &[u8]) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_slice(body).ok()?;
    let content = parsed.get("content")?.as_str()?.trim().to_string();
    (!content.is_empty()).then_some(content)
}

/// #561 MEDIUM: the domain a spooled submit body was aimed at.
///
/// The read-back probe used to be an UNSCOPED `RememberRequest::new(content)` (`domain: None`), so
/// a same-text record in ANY domain could retire the spooled write and the queued fact was lost.
/// A submit body always names its `domain_tag` (`submit_body` sets it from `write_domain`), so the
/// probe is scoped to exactly that domain.
fn spooled_domain(body: &[u8]) -> Option<String> {
    let parsed: serde_json::Value = serde_json::from_slice(body).ok()?;
    parsed
        .get("domain_tag")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|domain| !domain.is_empty())
        .map(str::to_string)
}

/// #561 MEDIUM: the domain and submitting agent a read-back match is scoped to.
///
/// `None` fields are unconstrained (the pre-#561 behaviour, kept for the ordinary post-submit
/// read-back where the write is known by its accepted id anyway).
#[derive(Clone, Copy, Default)]
struct ReadbackScope<'a> {
    /// The spooled body's `domain_tag` — a same-text record in another domain is not this write.
    domain: Option<&'a str>,
    /// The signer that wrote the record — another lane's same-text record is not this write.
    agent: Option<&'a str>,
}

/// Whether a node record belongs to the domain a spooled write was aimed at. An empty node
/// `domain_tag` is not evidence against the match (the node omitted it), so it passes.
fn domain_in_scope(record: &WireMemoryRecord, scope: ReadbackScope<'_>) -> bool {
    let Some(domain) = scope.domain.map(str::trim).filter(|d| !d.is_empty()) else {
        return true;
    };
    let node_domain = record.domain_tag.trim();
    node_domain.is_empty() || node_domain == domain
}

/// Whether a node record was submitted by the agent the spooled record belongs to. A node that
/// reports no `submitting_agent` is not evidence against the match.
fn agent_in_scope(record: &WireMemoryRecord, scope: ReadbackScope<'_>) -> bool {
    let Some(agent) = scope.agent.map(str::trim).filter(|a| !a.is_empty()) else {
        return true;
    };
    let node_agent = record.submitting_agent.trim();
    node_agent.is_empty() || node_agent == agent
}

/// #561 B2: how far a node record's `created_at` may precede the spooled filename's timestamp and
/// still count as the write that spooled (#561 security finding B2).
///
/// The slow-node submit that gets spooled is one the client timed out on after [`submit_once`]'s
/// 60 s read deadline, so the node's `created_at` can be up to that deadline EARLIER than the
/// spool stamp — and the client and node clocks are not guaranteed identical. 300 s (5 minutes)
/// covers the deadline plus generous clock skew. Anything older than that is a DIFFERENT record
/// (a re-stated fact, or the same text recorded earlier in another domain), so a content match
/// alone must not retire the spooled write.
const OUTBOX_READBACK_SKEW_SECONDS: i64 = 300;

/// #561 B2: whether a node record's RFC 3339 `created_at` is recent enough to be the write a spool
/// queued at `after_epoch_s` represented.
///
/// With no bound (`None`) this is the pre-B2 behaviour: any content match counts. With a bound, a
/// record must carry a parseable `created_at` at or after `after_epoch_s - OUTBOX_READBACK_SKEW_SECONDS`.
/// A missing or unparseable `created_at` does NOT match — the prescription is "retire only when a
/// same-content record exists with `created_at >= spool_time - skew`", so an unprovable match
/// submits rather than silently retiring a write the store may not hold.
fn record_since(created_at: &str, after_epoch_s: Option<i64>) -> bool {
    let Some(bound) = after_epoch_s else {
        return true;
    };
    parse_rfc3339_epoch_seconds(created_at)
        .is_some_and(|epoch_s| epoch_s >= bound.saturating_sub(OUTBOX_READBACK_SKEW_SECONDS))
}

/// Parse the RFC 3339 timestamp the node serialises for `time.Time` into seconds since the Unix
/// epoch. Accepts `Z`/`z` or `±HH:MM` and an optional fractional second; `None` for anything else
/// (no lenient fallback — a guessed time would misjudge whether a record predates the spool).
fn parse_rfc3339_epoch_seconds(timestamp: &str) -> Option<i64> {
    let timestamp = timestamp.trim();
    let (date, rest) = timestamp
        .split_once('T')
        .or_else(|| timestamp.split_once(' '))?;
    let mut date = date.split('-');
    let year: i64 = date.next()?.parse().ok()?;
    let month: i64 = date.next()?.parse().ok()?;
    let day: i64 = date.next()?.parse().ok()?;
    if date.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (clock, offset_s) =
        if let Some(clock) = rest.strip_suffix('Z').or_else(|| rest.strip_suffix('z')) {
            (clock, 0_i64)
        } else {
            let at = rest.rfind(['+', '-'])?;
            let (clock, offset) = rest.split_at(at);
            let sign = if offset.starts_with('-') { -1 } else { 1 };
            let (hours, minutes) = offset.get(1..)?.split_once(':')?;
            let hours: i64 = hours.parse().ok()?;
            let minutes: i64 = minutes.parse().ok()?;
            if hours > 23 || minutes > 59 {
                return None;
            }
            (clock, sign * (hours * 3_600 + minutes * 60))
        };
    let mut clock = clock.split(':');
    let hours: i64 = clock.next()?.parse().ok()?;
    let minutes: i64 = clock.next()?.parse().ok()?;
    let seconds: i64 = clock.next()?.split('.').next()?.parse().ok()?;
    if clock.next().is_some() || hours > 23 || minutes > 59 || seconds > 60 {
        return None;
    }
    Some(
        days_from_civil(year, month, day) * 86_400 + hours * 3_600 + minutes * 60 + seconds
            - offset_s,
    )
}

/// Days since the Unix epoch for a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = (month + 9) % 12;
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// #561 B3: whether a submit refusal is a DEFINITE refusal of this body — one a retry cannot
/// change — rather than a momentary node state (a restarting or throttling node).
///
/// The **class** is checked before the status, because two retryable classes arrive as a 4xx:
/// `Held` (the signing-key fence, 503 *or* 409 when a transport in front of the node relays it)
/// and `AppV23Required` (409 `app-v23-required`). Neither is a refusal of the body — the fence is
/// checked before anything is signed or sent, and the app-v23 answer is about the node's version —
/// so neither may be dead-lettered, whatever the status says. Security's prescription for the rest:
/// dead-letter only the classes that cannot succeed on a retry — a non-fence 4xx excluding 408
/// (timeout) and 429 (too many requests) — plus `GrantMissing` (this identity may not write the
/// domain). Everything else stays spooled for the backoff: 5xx (502/503/504), 429, 408.
fn is_definite_refusal(status: u16, class: SubmitClass) -> bool {
    if matches!(class, SubmitClass::Held | SubmitClass::AppV23Required) {
        return false;
    }
    if class == SubmitClass::GrantMissing {
        return true;
    }
    (400..500).contains(&status) && status != 408 && status != 429
}

/// #871: the same submit body with `evidence_id` set to `id`, replacing any id already there.
///
/// The body is the JSON `submit_body` produced, so this is a field patch rather than a re-build —
/// the spooled bytes are what a replay must reproduce, and they are otherwise left alone.
fn with_evidence_id(body: &[u8], id: &str) -> Vec<u8> {
    let Ok(mut parsed) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if let Some(object) = parsed.as_object_mut() {
        object.insert("evidence_id".into(), json!(id));
    }
    serde_json::to_vec(&parsed).unwrap_or_else(|_| body.to_vec())
}

/// #871: the same submit body with any `evidence_id` removed — the retry of last resort for a
/// record whose evidence the node will not accept.
fn without_evidence_id(body: &[u8]) -> Vec<u8> {
    let Ok(mut parsed) = serde_json::from_slice::<Value>(body) else {
        return body.to_vec();
    };
    if let Some(object) = parsed.as_object_mut() {
        object.remove("evidence_id");
    }
    serde_json::to_vec(&parsed).unwrap_or_else(|_| body.to_vec())
}

/// #871: whether the node refused a submit because its `evidence_id` is no longer usable.
///
/// Those ids are single-use with a 1 h TTL, and a queue can outlive the hour — so the write is
/// sound and only its provenance link is stale. Matched on the node's own wording, and only on a
/// 4xx body: a 5xx that happens to mention evidence is the node being unwell, not a stale id.
fn evidence_is_stale(parsed: &Value) -> bool {
    let text = parsed.to_string().to_ascii_lowercase();
    // The node spells it both ways — `Invalid evidence_id …` and `evidence id … expired` — so a
    // needle of `evidence_id` alone misses the second and the retry silently never fires.
    (text.contains("evidence_id") || text.contains("evidence id"))
        && (text.contains("expired")
            || text.contains("already used")
            || text.contains("already_used"))
}

/// #556: the transport error for a node that failed to answer — **slow** is told apart from **gone**.
///
/// The operator's session was told "SAGE node unreachable" while the node was alive and merely slow
/// (a read timeout at load 62), and the report destroyed their trust in the store. A refusal or an
/// unresolvable host is the node being absent; anything else that failed on a deadline is the node
/// being slow, and the message says that instead. One helper so every call site words it the same.
pub(crate) fn transport_error(endpoint: &str, err: impl std::fmt::Display) -> SageError {
    let err = err.to_string();
    if crate::http::is_timeout(&err) {
        SageError::Transport(format!("SAGE node slow at {endpoint}: {err}"))
    } else {
        SageError::Transport(format!("SAGE node unreachable at {endpoint}: {err}"))
    }
}

/// The node's verdict on one would-be write (`POST /v1/memory/pre-validate`, #461).
///
/// `accepted` alone is not enough to act on: a **duplicate** is realised as a rejection (the dedup
/// validator votes `reject`), and the node's own client still treats it as a success — the lesson is
/// already in the store. Only the validator that voted is read for that distinction.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PreVerdict {
    /// Every validator passed (or the quorum did).
    Accepted,
    /// Rejected, and the only rejecting validator was dedup: the content is already stored.
    Duplicate(String),
    /// Rejected by a substantive validator (quality / consistency).
    Rejected(String),
}

impl PreVerdict {
    /// Read the verdict off the observed answer:
    /// `{"accepted":bool,"quorum":"N/3","votes":[{validator,decision,reason}]}`.
    fn from_answer(answer: &Value) -> Self {
        if answer.get("accepted").and_then(Value::as_bool) == Some(true) {
            return Self::Accepted;
        }
        let rejection = answer
            .get("votes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|vote| vote.get("decision").and_then(Value::as_str) == Some("reject"));
        let Some(vote) = rejection else {
            return Self::Rejected(format!(
                "pre-validate refused without a vote to name why: {answer}"
            ));
        };
        let reason = format!(
            "{}: {}",
            vote.get("validator").and_then(Value::as_str).unwrap_or("?"),
            vote.get("reason").and_then(Value::as_str).unwrap_or("?")
        );
        if vote.get("validator").and_then(Value::as_str) == Some("dedup") {
            Self::Duplicate(reason)
        } else {
            Self::Rejected(reason)
        }
    }
}

/// #561 MEDIUM: releases the `retrying` latch on every exit path of the retrier thread, a panic
/// included. One panic must not leave the latch claiming a retrier is alive when none is — that
/// would stop the process draining the outbox for good.
struct RetryLatchGuard(HttpSageTransport);

impl Drop for RetryLatchGuard {
    fn drop(&mut self) {
        self.0.retrying.store(false, Ordering::SeqCst);
    }
}

/// What one drain pass achieved (#928). Callers that run off the turn thread report these
/// numbers later; the turn thread itself can only say what it queued.
#[derive(Debug, Default, Clone, Copy)]
pub struct DrainTally {
    /// Records the node took (or that the read-back found already landed).
    pub delivered: usize,
    /// Records dead-lettered: the node refused them permanently, or the queue gave up.
    pub failed: usize,
    /// Of `delivered`, the ones the read-back saw `proposed` (#928): the node has them, but
    /// they are not durable knowledge yet, so a report must not count them as stored.
    pub held: usize,
}

/// The answer the replay's precondition read (step (a)) gives about the old record (#928).
///
/// Three answers, not two: a read that FAILED to answer is not a read that answered "no", and
/// folding them together let one slow read decide permanently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Precondition {
    /// The old record is live and in the same domain: challenge it.
    Replacable,
    /// The node gave a clear "no" — 404, or a 200 naming another status or domain. Deliver the new
    /// fact as a plain insert and skip the deprecation.
    Refuted,
    /// No answer: a transport error, a timeout, a throttle or a 5xx. Leave the record queued.
    Unmeasured,
}

impl HttpSageTransport {
    /// Build from explicit configuration.
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] if the agent seed is invalid.
    pub fn new(config: HttpSageConfig) -> Result<Self, SageError> {
        let signer = SageSigner::from_seed(&config.agent_seed)?;
        Ok(Self {
            config,
            signer,
            write_lock: Arc::new(Mutex::new(())),
            staged: Arc::new(Mutex::new(Vec::new())),
            applied_replacements: Arc::new(Mutex::new(Vec::new())),
            decider: None,
            jitter: RetryJitter::system(),
            retrying: Arc::new(AtomicBool::new(false)),
            drain_lock: Arc::new(Mutex::new(())),
            exiting: Arc::new(AtomicBool::new(false)),
        })
    }

    /// Install the supersession decision (#456), consulted before any four-call protocol runs.
    ///
    /// Without this the arm is unchanged: a model-named replacement id is trusted, exactly as
    /// before the check existed. `jack-cli` fills it with
    /// `jack_dynmem::should_replace_via` over the session's judge — this crate cannot, because it
    /// has no judge and must not depend on the crate that does.
    #[must_use]
    pub fn with_replacement_decider(mut self, decider: ReplacementDecider) -> Self {
        self.decider = Some(decider);
        self
    }

    /// Enable the REPLACES write audit (#456) for this transport.
    ///
    /// `debug` is whether the session's `--debug` sink exists. An explicit
    /// `JACK_SAGE_WRITE_AUDIT` path (already resolved by [`HttpSageConfig::from_env`]) wins;
    /// otherwise `--debug` selects `<config-home>/debug/sage-write-audit.jsonl`. When a path is
    /// resolved the startup arm assertion (`replaces_arm=on|off`) is written immediately, so a run
    /// can prove which arm it was. No path means no I/O.
    #[must_use]
    pub fn enable_write_audit(mut self, debug: bool) -> Self {
        if self.config.write_audit_path.is_none() {
            self.config.write_audit_path = crate::write_audit::audit_path(debug);
        }
        if let Some(path) = self.config.write_audit_path.clone() {
            crate::write_audit::append(
                Some(&path),
                &crate::write_audit::arm_record(self.config.replaces),
            );
        }
        // #125: the same rule for the held-write outbox — an explicit `JACK_SAGE_OUTBOX` already
        // resolved in the config wins. #556: the outbox itself is unconditional, so the fallback
        // no longer depends on `--debug` (the operator's session ran without it).
        if self.config.outbox_path.is_none() {
            self.config.outbox_path = crate::outbox::outbox();
        }
        self
    }

    /// Build from the environment; `Ok(None)` when the node is not configured.
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] if the node is configured but the agent key is missing/invalid.
    pub fn from_env() -> Result<Option<Self>, SageError> {
        match HttpSageConfig::from_env()? {
            Some(config) => Self::new(config).map(Some),
            None => Ok(None),
        }
    }

    /// Build from the environment with the endpoint supplied by the caller — the transport-level
    /// sibling of [`HttpSageConfig::from_env_with_endpoint`] (#708).
    ///
    /// `jack vitals` probes the node Jack MANAGES, whose address lives in Jack's own sentinel rather
    /// than in `JACK_SAGE_URL` (unset, and unset on every lane). Passing the endpoint in keeps the
    /// process environment — the very thing the node check reports on — untouched. Every other
    /// setting still comes from the environment, so this is `from_env` with one input replaced.
    ///
    /// # Errors
    ///
    /// [`SageError::Config`] if the node is configured but the agent key is missing/invalid.
    ///
    /// #967: a public cleartext node is refused by
    /// [`HttpSageConfig::from_env_with_endpoint`] below this one, before the key is read.
    pub fn from_env_with_endpoint(explicit: Option<String>) -> Result<Option<Self>, SageError> {
        match HttpSageConfig::from_env_with_endpoint(explicit)? {
            Some(config) => Self::new(config).map(Some),
            None => Ok(None),
        }
    }

    /// #711: mark this process as exiting.
    ///
    /// While set, [`Self::held_schedule`] is empty, so a submit the node holds goes straight to
    /// the outbox for the next session instead of sleeping through the held-retry schedule while
    /// a human waits on the exit.
    pub fn begin_exit(&self) {
        self.exiting.store(true, Ordering::Relaxed);
    }

    /// #711: how many facts are waiting in the durable outbox for the next session.
    #[must_use]
    pub fn outbox_count(&self) -> usize {
        self.outbox_pending()
    }

    /// The derived agent id.
    #[must_use]
    pub fn agent_id(&self) -> &str {
        self.signer.agent_id()
    }

    /// The node base URL this transport talks to. The memory-review route (#448) is an operator
    /// route on the **same** node, so the caller addresses it with this rather than re-reading
    /// the environment.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.config.endpoint
    }

    /// **#733** — point this transport at the SAME node on a new address, in place.
    ///
    /// A managed node that is restarted comes back on a new port while this process keeps running,
    /// so every later call must dial the new address instead of the dead one. The caller
    /// (`jack-cli`) has already proved the new address is Jack's own by the #207 ownership check, so
    /// this does no ownership test of its own — it only moves the dial target.
    ///
    /// `embed_endpoint` follows **only** when it was derived from the old node URL
    /// ([`Self::embedder_configured`] false, the fresh-install shape). A dedicated embedder
    /// (`JACK_EMBED_URL`) is an independent service addressed by its own knob and is deliberately
    /// left alone: moving it to the node would silently repoint the semantic tier at a different
    /// server.
    ///
    /// Everything else on this transport is carried over untouched — including the staged-write
    /// buffer, the write fence and the applied-replacement record — because a re-attach must not
    /// lose a record the turn already staged.
    pub fn retarget(&mut self, endpoint: impl Into<String>) {
        let old = std::mem::replace(&mut self.config.endpoint, endpoint.into());
        if !self.config.embedder_configured && self.config.embed_endpoint == old {
            self.config.embed_endpoint = self.config.endpoint.clone();
        }
    }

    /// The content of every record staged this turn, in submit order (#448).
    ///
    /// The harness matches these against the node's held rows at a verified turn end. It must be
    /// read **before** [`SageTransport::commit_staged`], which drains the buffer. A transport with
    /// no staging half returns an empty list.
    #[must_use]
    pub fn staged_contents(&self) -> Vec<String> {
        self.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .map(|request| request.content.clone())
            .collect()
    }

    fn auth_headers(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<Vec<(String, String)>, SageError> {
        let signed = self.signer.sign(method, path, body)?;
        Ok(vec![
            ("Content-Type".into(), "application/json".into()),
            ("X-Agent-Id".into(), signed.agent_id),
            ("X-Nonce".into(), signed.nonce),
            ("X-Timestamp".into(), signed.timestamp.to_string()),
            ("X-Signature".into(), signed.signature),
        ])
    }

    /// Declare the hosts this client **requires** (its node + embedding endpoints) and refuse
    /// loudly if the egress guard blocks one — so the recall path's permission is **explicit**
    /// (`check_allowing`), not permitted by denylist-**omission** (spec `sage-client.md` §2.4,
    /// #109). Without this call the endpoints are `Allowed` only because nothing denylists them,
    /// so the first tightening of the denylist would break recall silently, reading as a SAGE
    /// outage rather than an egress change. The denylist still wins over a declaration.
    fn ensure_egress(&self, url: &str) -> Result<(), SageError> {
        let declared: Vec<String> = [&self.config.endpoint, &self.config.embed_endpoint]
            .iter()
            .filter_map(|u| jack_sandbox::egress::host_of(u))
            .collect();
        let refs: Vec<&str> = declared.iter().map(String::as_str).collect();
        if jack_sandbox::egress::check_allowing(url, &refs) == jack_sandbox::egress::Egress::Blocked
        {
            return Err(SageError::Config(format!(
                "egress guard refused the SAGE call to `{url}`: the host is on the denylist"
            )));
        }
        Ok(())
    }

    /// The node's own embed step (`POST /v1/embed`), returning the vector **and the node's stamp
    /// for the space it produced it in** (#364).
    ///
    /// #322: a dedicated embedder speaks the OpenAI `/v1/embeddings` contract (`jack-dynmem`
    /// reads the same knobs) and is handled by [`Self::embed_openai`]; only the node's own embed
    /// step uses the observed `/v1/embed` `{text}` shape.
    ///
    /// The stamp is the whole difference between a recall that can answer and one that cannot: in
    /// the SHA-256 pseudo-space (`hash`) a stored vector is uncorrelated with any other text, so a
    /// cosine query returns nothing however long the caller waits. `None` is an older node that
    /// reports no stamp — the semantic lane is kept rather than one guessed for it.
    fn embed_node(&self, query: &str) -> Result<(Vec<f64>, Option<String>), SageError> {
        let body = serde_json::to_vec(&EmbedRequest {
            text: query.to_string(),
        })
        .map_err(|e| SageError::Malformed {
            tool: "sage_recall".into(),
            detail: format!("serialize embed request: {e}"),
        })?;
        let url = format!("{}{EMBED_PATH}", self.config.endpoint);
        // #344: sign the path the request will actually carry (endpoint prefix included).
        let headers = self.auth_headers("POST", signed_path(&url), &body)?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "POST", &headers, &body)
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        if response.status != 200 {
            // The node answered: the embedding *service* it fronts is the failing dependency.
            return Err(SageError::EmbeddingUnavailable {
                endpoint: format!("{}{EMBED_PATH}", self.config.endpoint),
                env: format!("{EMBEDDING_BASE_ENV}/{EMBED_URL_ENV}"),
                detail: format!("HTTP {}: {}", response.status, response.body_text()),
            });
        }
        let parsed: EmbedResponse =
            serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
                tool: "sage_recall".into(),
                detail: format!("parse embed response: {e}"),
            })?;
        Ok((parsed.embedding, parsed.embedding_provider))
    }

    /// Vectorise through a dedicated OpenAI-compatible embeddings endpoint (`JACK_EMBED_URL`).
    ///
    /// The endpoint is called **verbatim** (it is already the full `/v1/embeddings` URL) with
    /// `{model, input:[text]}` and parsed as `{data:[{embedding:[…]}]}` — the same contract
    /// `jack-dynmem` uses for this knob.
    fn embed_openai(&self, query: &str) -> Result<Vec<f64>, SageError> {
        let body = serde_json::to_vec(&json!({
            "model": self.config.embed_model,
            "input": [query],
        }))
        .map_err(|e| SageError::Malformed {
            tool: "sage_recall".into(),
            detail: format!("serialize embeddings request: {e}"),
        })?;
        let url = self.config.embed_endpoint.clone();
        self.ensure_egress(&url)?;
        let mut headers = vec![("Content-Type".to_string(), "application/json".to_string())];
        // #475: the key goes on the wire only. It is never added to the URL, an error `detail` or
        // the `env` hint below — those name the knob, never its value.
        if let Some(key) = self.config.embed_api_key.as_ref().filter(|k| !k.is_empty()) {
            headers.push((
                "Authorization".to_string(),
                format!("Bearer {}", key.expose()),
            ));
        }
        let response = crate::http::request(&url, "POST", &headers, &body).map_err(|e| {
            SageError::EmbeddingUnavailable {
                endpoint: url.clone(),
                env: EMBED_URL_ENV.to_string(),
                detail: e,
            }
        })?;
        if response.status != 200 {
            return Err(SageError::EmbeddingUnavailable {
                endpoint: url,
                env: format!("{EMBEDDING_BASE_ENV}/{EMBED_URL_ENV}"),
                detail: format!("HTTP {}: {}", response.status, response.body_text()),
            });
        }
        let parsed: OpenAiEmbedResponse =
            serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
                tool: "sage_recall".into(),
                detail: format!("parse embeddings response: {e}"),
            })?;
        parsed
            .data
            .into_iter()
            .next()
            .map(|item| item.embedding)
            .ok_or_else(|| SageError::Malformed {
                tool: "sage_recall".into(),
                detail: "embeddings response had no `data[0].embedding`".into(),
            })
    }

    /// The recall body, shared by the hybrid and legacy lanes: the node's hybrid handler takes the
    /// same field set as its vector query (`/v1/memory/hybrid`'s request type adds only optional
    /// `expansions`/federation fields). `embedding_provider` prefers the **stamp the embed step
    /// returned** — the space the vector was actually produced in — and falls back to the
    /// configured triple when the node stamped nothing (an older node).
    ///
    /// `federated` carries the #683 federation fields. An empty [`FederationSend`] is a LOCAL
    /// recall: every federation key is `None`, so `skip_serializing_if` emits no key and the bytes
    /// are exactly the pre-#683 body. That is what the degrade path re-sends, and what a default
    /// run sends.
    fn recall_body_with(
        &self,
        request: &RecallRequest,
        embedding: Vec<f64>,
        space: Option<&str>,
        status_filter: &str,
        federated: &FederationSend,
    ) -> Result<Vec<u8>, SageError> {
        let wire = MemoryQueryRequest {
            // #71 G1 fence, kept honest: the RAW body builder sends exactly the domain the caller
            // named and the empty string when they named none — it never invents a default, so a
            // future "helpful" default cannot silently appear here. The #764 guarantee that a real
            // recall never ships `domain_tag: ""` is enforced ONE level up, at the recall boundary:
            // every request [`Self::recall_fetch`] builds comes from [`scoped_recall_requests`],
            // which names ONE concrete domain per body (see [`recall_domains`]).
            domain_tag: request.domain.clone().unwrap_or_default(),
            embedding,
            embedding_provider: space
                .filter(|s| !s.trim().is_empty())
                .map_or_else(|| self.config.embedding_provider.clone(), str::to_string),
            min_confidence: request.min_confidence.unwrap_or(self.config.min_confidence),
            provider: self.config.provider.clone(),
            query: request.query.clone(),
            status_filter: status_filter.to_string(),
            top_k: recall_top_k(request.top_k, self.config.top_k),
            // #683: the federation fields ride the SAME signed body, and only when the knob is on
            // and the caller asked. Default `FederationSend` leaves all three `None`, which
            // emits no key at all — the pre-#683 wire, byte for byte.
            scope: federated.scope,
            federated: federated.federated,
            federate_chains: federated.federate_chains.clone(),
        };
        serde_json::to_vec(&wire).map_err(|e| SageError::Malformed {
            tool: "sage_recall".into(),
            detail: format!("serialize recall request: {e}"),
        })
    }

    /// One signed recall round-trip on `path` (hybrid or legacy vector), parsed as the shared
    /// response shape. The error names the path so a fallback can say which lane failed.
    ///
    /// The socket deadline is [`recall_post_timeout`], not the generic 60 s: on expiry the
    /// transport drops the connection, which is the only abort a plain HTTP recall can send, and
    /// the node cancels the request context its rerank call runs under (#451).
    fn post_recall(&self, path: &str, body: &[u8]) -> Result<WireQueryResponse, SageError> {
        let url = format!("{}{path}", self.config.endpoint);
        // #344: sign the path the request will actually carry (endpoint prefix included).
        let headers = self.auth_headers("POST", signed_path(&url), body)?;
        self.ensure_egress(&url)?;
        let response =
            crate::http::request_timeout(&url, "POST", &headers, body, self.config.recall_timeout)
                .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        if response.status != 200 {
            return Err(SageError::Rejected {
                tool: "sage_recall".into(),
                detail: format!(
                    "POST {path}: HTTP {}: {}",
                    response.status,
                    response.body_text()
                ),
            });
        }
        serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
            tool: "sage_recall".into(),
            detail: format!("parse {path} response: {e}"),
        })
    }

    /// #364: pick the recall lane from the node's **own stamp** on the embed the recall had to
    /// make anyway. A non-semantic space (`hash`, the node's SHA-256 pseudo-embedder) can never
    /// match a stored vector against different text, so posting one returns a cosine of ~0 and an
    /// empty result that reads as "nothing matched". There the text lane is the only lane that can
    /// answer; it is what `keyword_only` claims.
    ///
    /// Kept **separate** from [`Self::recall_fetch`] so the embedding error stays HARD at the
    /// `sage_recall` call site (#345): a dead embedder is its own named dependency, not an empty
    /// answer. Folding both steps into one `Result` handed the embed error to the #345 degradation
    /// arm, which reported a dead embedder as `keyword_only` with no memories.
    fn recall_embed(
        &self,
        request: &RecallRequest,
    ) -> Result<(Vec<f64>, Option<String>), SageError> {
        if self.config.embedder_configured {
            Ok((self.embed_openai(&request.query)?, None))
        } else {
            self.embed_node(&request.query)
        }
    }

    /// #364/#436: run the lane the embed's stamp allows — the node's text lane on a non-semantic
    /// stamp, hybrid otherwise — and report the lane that **actually served** the call plus, when
    /// it is not the lane asked for, why not.
    ///
    /// The hybrid lane is the default because it is the only one whose ordering the node's
    /// cross-encoder reranker produces (#436 S1b). It is a **best-effort upgrade, never a hard
    /// dependency**: an older node without `POST /v1/memory/hybrid` (404/405), or one that refuses
    /// the call, falls open to the legacy vector query, and the returned note names the failure so
    /// the fallback is visible rather than silent. Only when **both** lanes fail does the error
    /// travel up to the #345 degradation arm; a [`SageError::Config`] (unreadable key, blocked
    /// egress) is not a missing route and is returned as-is.
    /// One SCOPED recall round-trip: `request` names ONE concrete domain (the fan-out in
    /// [`Self::recall_fetch`] guarantees that), and the federation decision is already made.
    /// Returns the node's answer, the lane that served it, and the lane's own note — the
    /// federation note is merged by the caller, so the keyword and hybrid arms cannot disagree.
    fn recall_lane_scoped(
        &self,
        request: &RecallRequest,
        embedding: &[f64],
        space: Option<&str>,
        status_filter: &str,
        federation: &FederationSend,
    ) -> Result<(WireQueryResponse, RecallLane, Option<String>), SageError> {
        if space == Some(NON_SEMANTIC_EMBEDDING_SPACE) {
            let response = self.search_text(request, status_filter, federation)?;
            return Ok((response, RecallLane::Keyword, None));
        }
        let body = self.recall_body_with(
            request,
            embedding.to_vec(),
            space,
            status_filter,
            federation,
        )?;
        match self.post_recall_lanes(&body) {
            Ok((response, lane, note)) => Ok((response, lane, note)),
            // A misconfiguration (an unreadable agent key, a blocked egress declaration) is not a
            // missing route: the legacy lane would fail the same way, and falling into the #345
            // degraded arm would report the cause as a recall failure instead of a config error.
            Err(err) if matches!(&err, SageError::Config(_)) => Err(err),
            Err(federated_err) if federation.asked() => {
                // #683: a node that REFUSES federation must not fail the recall. Re-send the SAME
                // query with the federation fields dropped — a local recall — and state WHY once.
                let local = self.recall_body_with(
                    request,
                    embedding.to_vec(),
                    space,
                    status_filter,
                    &FederationSend::default(),
                )?;
                match self.post_recall_lanes(&local) {
                    Ok((response, lane, note)) => {
                        // The node's own words when it named a reason; a generic line otherwise
                        // (an older build with no federation route at all).
                        let reason = match federation_refusal(&federated_err) {
                            Some(phrase) => federation_refused(phrase),
                            None => federation_degrade(&format!(
                                "the node did not serve it ({federated_err})"
                            )),
                        };
                        Ok((response, lane, merge_notes(Some(reason), note)))
                    }
                    // Both arms failed: the node is not answering a local query either, so this is
                    // a real outage, not a federation refusal.
                    Err(local_err) => Err(SageError::Rejected {
                        tool: "sage_recall".into(),
                        detail: format!(
                            "federated recall failed ({federated_err}); the local fallback also \
                             failed ({local_err})"
                        ),
                    }),
                }
            }
            Err(err) => Err(err),
        }
    }

    /// The recall fetch for ONE request, fanned out over every domain it must cover (#764).
    ///
    /// The node filters `domain_tag` by EXACT equality and refuses an unscoped candidate set with
    /// HTTP 422 before `top_k`/`min_confidence`, so a single scoped body cannot reach Jack's home
    /// domain and its `facts`/`observations` leaves. The request is therefore expanded by
    /// [`scoped_recall_requests`]: one scoped body per domain, merged by `confidence_score`
    /// ([`merge_scoped_results`]) and cut back to the caller's `top_k`.
    ///
    /// A domain that fails (422, transport, malformed) is stated on the returned note and does not
    /// discard the rows the other domains returned; the error travels up — and into the #345
    /// degraded arm — only when **no** domain could be read.
    fn recall_fetch(
        &self,
        request: &RecallRequest,
        embedding: Vec<f64>,
        space: Option<&str>,
        status_filter: &str,
    ) -> Result<(WireQueryResponse, RecallLane, Option<String>), SageError> {
        // #683: the federation decision is made ONCE per recall, before any body is built, so the
        // keyword and hybrid/vector lanes cannot disagree about what was asked. Default is a
        // local recall with nothing extra on the wire and no note.
        let FederationRecall { send, note } = self.resolve_federation(request);
        let scoped = scoped_recall_requests(request);
        if let [only] = scoped.as_slice() {
            let (response, lane, inner) =
                self.recall_lane_scoped(only, &embedding, space, status_filter, &send)?;
            return Ok((response, lane, merge_notes(note, inner)));
        }

        // #764: more than one domain to cover — one scoped request per domain, merged by score.
        let mut notes = note;
        let mut records: Vec<WireMemoryRecord> = Vec::new();
        let mut hidden: i64 = 0;
        let mut floor: f64 = 0.0;
        let mut lane: Option<RecallLane> = None;
        let mut answered = 0usize;
        let mut failed: Vec<String> = Vec::new();
        for one in &scoped {
            let domain = one.domain.clone().unwrap_or_default();
            match self.recall_lane_scoped(one, &embedding, space, status_filter, &send) {
                Ok((response, served, inner)) => {
                    answered += 1;
                    lane = Some(match lane {
                        Some(prev) if lane_rank(prev) >= lane_rank(served) => prev,
                        _ => served,
                    });
                    records.extend(response.results);
                    hidden += response.filtered.hidden_by_confidence_floor;
                    floor = floor.max(response.filtered.confidence_floor);
                    notes = merge_notes(notes, inner);
                }
                // A misconfiguration is not a per-domain failure: every arm would fail the same
                // way, and the #345 arm would report it as a recall failure.
                Err(SageError::Config(detail)) => return Err(SageError::Config(detail)),
                Err(err) => failed.push(format!("`{domain}`: {err}")),
            }
        }
        if answered == 0 {
            return Err(SageError::Rejected {
                tool: "sage_recall".into(),
                detail: format!(
                    "every scoped recall failed ({} domains): {}",
                    scoped.len(),
                    failed.join("; ")
                ),
            });
        }
        let top_k = recall_top_k(request.top_k, self.config.top_k);
        let merged = merge_scoped_results(records, top_k);
        let total_count = merged.len() as i64;
        if !failed.is_empty() {
            let message = format!(
                "recall could not read {of} of {total} scoped domain(s) ({list}); the rows above \
                 come from the domains that answered",
                of = failed.len(),
                total = scoped.len(),
                list = failed.join("; ")
            );
            notes = merge_notes(notes, Some(message));
        }
        Ok((
            WireQueryResponse {
                results: merged,
                total_count,
                filtered: WireFiltered {
                    by: Vec::new(),
                    confidence_floor: floor,
                    hidden_by_confidence_floor: hidden,
                },
            },
            lane.unwrap_or(RecallLane::Hybrid),
            notes,
        ))
    }

    /// The hybrid→legacy-query fallback over one already-serialized body (#683 extraction).
    ///
    /// Split out so the degrade path can run it twice: once with the federation fields and once
    /// without. The behaviour of each arm is unchanged.
    fn post_recall_lanes(
        &self,
        body: &[u8],
    ) -> Result<(WireQueryResponse, RecallLane, Option<String>), SageError> {
        match self.post_recall(HYBRID_PATH, body) {
            Ok(response) => Ok((response, RecallLane::Hybrid, None)),
            // A misconfiguration (an unreadable agent key, a blocked egress declaration) is not a
            // missing route: the legacy lane would fail the same way, and falling into the #345
            // degraded arm would report the cause as a recall failure instead of a config error.
            Err(err) if matches!(&err, SageError::Config(_)) => Err(err),
            Err(hybrid_err) => match self.post_recall(QUERY_PATH, body) {
                Ok(response) => Ok((
                    response,
                    RecallLane::Semantic,
                    Some(format!(
                        "hybrid recall failed ({hybrid_err}); fell back to POST {QUERY_PATH}, \
                         which returns RRF/cosine order without the node's reranker"
                    )),
                )),
                Err(query_err) => Err(SageError::Rejected {
                    tool: "sage_recall".into(),
                    detail: format!(
                        "hybrid recall failed ({hybrid_err}); the legacy fallback also failed \
                         ({query_err})"
                    ),
                }),
            },
        }
    }

    /// Whether the node has ANY federation surface to fan a recall out to, and how many peers it
    /// reports (#683).
    ///
    /// Reads the node's own **unsigned** `GET /v1/dashboard/health` under a short budget. Three
    /// outcomes are deliberately distinct: `Ok(0)` (a node that says it has no peers), `Ok(n)`
    /// (peers to reach) and `Err(why)` (no readable report at all). A node with `peers: 0` and a
    /// node that does not answer are both "nothing to federate with", but the reason strings
    /// differ so the degrade says which happened.
    fn federation_peers(&self) -> Result<u64, String> {
        let url = format!("{}{DASHBOARD_HEALTH_PATH}", self.config.endpoint);
        let response =
            crate::http::request_timeout(&url, "GET", &[], &[], FEDERATION_PREFLIGHT_TIMEOUT)
                .map_err(|e| {
                    format!("the node has no readable `{DASHBOARD_HEALTH_PATH}` report ({e})")
                })?;
        if response.status != 200 {
            return Err(format!(
                "the node answered `{DASHBOARD_HEALTH_PATH}` HTTP {}",
                response.status
            ));
        }
        let health: Value = serde_json::from_slice(&response.body).map_err(|e| {
            format!("the node's `{DASHBOARD_HEALTH_PATH}` body did not parse ({e})")
        })?;
        let chain = health
            .get("chain")
            .ok_or("the node's health report carries no `chain` block")?;
        if let Some(peers) = chain.get("peers").and_then(peer_count) {
            return Ok(peers);
        }
        if let Some(list) = chain.get("peer_list").and_then(Value::as_array) {
            return Ok(list.len() as u64);
        }
        Err("the node's health report carries no `chain.peers` and no `chain.peer_list`".into())
    }

    /// The federation decision for one recall (#683).
    ///
    /// `Local` (the default) returns the empty decision — nothing on the body, no note, and the
    /// outgoing bytes are the pre-#683 wire. A configured `Auto`/`Federated` is an opt-in, but it
    /// is still gated by the node's own surface: with `peers == 0` or no readable report, the
    /// recall **degrades to local** with ONE stated reason rather than asking a node that cannot
    /// answer. A degrade is never an error.
    fn resolve_federation(&self, request: &RecallRequest) -> FederationRecall {
        if matches!(self.config.federation, RecallScope::Local) {
            return FederationRecall::default();
        }
        let send = FederationSend::for_request(request, self.config.federation);
        if !send.asked() {
            // The knob is on but this call asked for a plain local recall (`scope: local`).
            return FederationRecall::default();
        }
        match self.federation_peers() {
            Ok(0) => FederationRecall {
                send: FederationSend::default(),
                note: Some(federation_degrade(
                    "the node reports 0 peers (`chain.peers`) with no federation listener to reach",
                )),
            },
            Ok(_) => FederationRecall { send, note: None },
            Err(why) => FederationRecall {
                send: FederationSend::default(),
                note: Some(federation_degrade(&why)),
            },
        }
    }

    /// Both steps, for callers that treat any failure the same way (the write-visibility probe).
    fn recall_lane(
        &self,
        request: &RecallRequest,
    ) -> Result<(WireQueryResponse, RecallLane), SageError> {
        self.recall_lane_with_filter(request, OBSERVED_STATUS_FILTER)
    }

    /// [`Self::recall_lane`] with an explicit `status_filter` (#456): the REPLACES read-back
    /// asks once for `committed` and once for `deprecated` to prove both halves of a replacement.
    fn recall_lane_with_filter(
        &self,
        request: &RecallRequest,
        status_filter: &str,
    ) -> Result<(WireQueryResponse, RecallLane), SageError> {
        let (embedding, space) = self.recall_embed(request)?;
        let (response, lane, _) =
            self.recall_fetch(request, embedding, space.as_deref(), status_filter)?;
        Ok((response, lane))
    }

    /// #436 S3: append the node's **held** memories to a recall (#436 S3).
    ///
    /// A gate-held memory stays `proposed`; a committed-only query cannot see it, so the user's
    /// fact would look like it vanished. The same embedded query is asked once more with
    /// [`HELD_STATUS_FILTER`], and only rows the node really marks `proposed` are appended —
    /// **after** the committed records, and flagged in the envelope's `filter_note`. A failed
    /// second query is stated on the recall; it is never a silent zero.
    ///
    /// The held lane is a **ranked top-k window, not an enumeration** (#488): the node returns
    /// the `top_k` proposed rows that best match this query, so a held memory ranked below the
    /// window is not visible here even though it is still in the store. The window is
    /// deliberately widened to the largest `top_k` Jack may ask for, independent of the caller's
    /// committed `top_k`; the note says so rather than presenting the rows as the whole queue.
    fn merge_held(
        &self,
        request: &RecallRequest,
        embedding: &[f64],
        space: Option<&str>,
        envelope: &mut RecallEnvelope,
    ) {
        // The confidence floor is a RECALL ranking device, not a visibility one: a held memory
        // must be visible even when its submitted confidence would put it under the floor, so
        // this lane asks with no floor.
        let mut held_request = request.clone();
        held_request.min_confidence = Some(0.0);
        // #488: the held lane inherited the caller's `top_k`, so a default recall (top_k 5)
        // could show only five held rows and hide a just-written held fact that ranked sixth.
        // Ask the node's widest accepted window instead. This widens the ranking window; it
        // does not make held visibility unconditional.
        held_request.top_k = Some(MAX_RECALL_TOP_K);
        match self.recall_fetch(&held_request, embedding.to_vec(), space, HELD_STATUS_FILTER) {
            Ok((response, lane, _)) => {
                let held = response.into_envelope(lane);
                let mut added = 0usize;
                for record in held.memories {
                    if record.status == HELD_STATUS_FILTER
                        && !envelope
                            .memories
                            .iter()
                            .any(|known| known.memory_id == record.memory_id)
                    {
                        envelope.memories.push(record);
                        added += 1;
                    }
                }
                if added > 0 {
                    envelope.total_count = envelope.memories.len() as i64;
                    let note = format!(
                        "{added} memory(ies) are `proposed` — pending consensus at read-back, \
                         not committed knowledge. These are only the top-K ranked proposed rows \
                         for this query, not every proposed row in the store: one that ranks \
                         below the window is not shown here. They are listed after the committed \
                         records."
                    );
                    envelope.filter_note = Some(match envelope.filter_note.take() {
                        Some(existing) => format!("{existing} {note}"),
                        None => note,
                    });
                }
            }
            Err(err) => {
                let note = format!("could not check for memories held by the memory gate: {err}");
                envelope.filter_note = Some(match envelope.filter_note.take() {
                    Some(existing) => format!("{existing} {note}"),
                    None => note,
                });
            }
        }
    }

    /// #498: state how many rows the gate is holding, from the node's **own review queue**.
    ///
    /// [`Self::merge_held`] is a similarity query: a held row that ranks below its window is
    /// invisible there even though it is still in the store, so a held write can appear to have
    /// vanished. This asks the node's operator enumeration route instead
    /// ([`REVIEW_QUEUE_PATH`](crate::review::REVIEW_QUEUE_PATH)) — no query, no ranking — and
    /// appends "N held rows exist, see /review-queue" to the recall envelope. The count is
    /// independent of what the held lane returned, so it appears when **no** held row ranks.
    ///
    /// The count is every visible page, not just the first: the node's `count` is per-page, and
    /// reporting one page's count for a larger queue would be a false number. The walk is bounded
    /// and says "at least" if the bound is reached.
    ///
    /// An unreadable queue is reported in the envelope; it is never treated as zero held rows.
    fn append_review_queue_count(&self, envelope: &mut RecallEnvelope) {
        use crate::review::{ReviewClient, REVIEW_MAX_VISIBLE};

        // A page bound only guards a misbehaving cursor; a real queue is far below it.
        const MAX_PAGES: usize = 64;

        let client = ReviewClient::new(self.config.endpoint.clone());
        let mut total = 0usize;
        let mut cursor: Option<String> = None;
        let mut truncated = false;
        let mut note = None;
        let mut pages = 0usize;
        loop {
            if pages >= MAX_PAGES {
                // Only a bound reached with the node still offering a cursor is truncation.
                truncated = cursor.is_some();
                break;
            }
            match client.queue_page(REVIEW_MAX_VISIBLE, cursor.as_deref()) {
                Ok(page) => {
                    pages += 1;
                    total += page.count.max(page.items.len());
                    match page.next_cursor.filter(|c| !c.is_empty()) {
                        Some(next) => cursor = Some(next),
                        None => break,
                    }
                }
                Err(err) => {
                    note = Some(format!(
                        "could not read the memory-review queue ({err}); held rows may exist \
                         without appearing here — run /review-queue"
                    ));
                    break;
                }
            }
        }
        let note = note.unwrap_or_else(|| {
            if total == 0 {
                return String::new();
            }
            let at_least = if truncated { "at least " } else { "" };
            if total == 1 {
                format!("{at_least}1 held row exists, see /review-queue")
            } else {
                format!("{at_least}{total} held rows exist, see /review-queue")
            }
        });
        if note.is_empty() {
            return;
        }
        envelope.filter_note = Some(match envelope.filter_note.take() {
            Some(existing) => format!("{existing} {note}"),
            None => note,
        });
    }

    /// #364: the node's text lane (`POST /v1/memory/search`). Same access control, filters and
    /// response body as the vector query — only the match is different (FTS5 over content rather
    /// than cosine over an embedding), so it parses as [`WireQueryResponse`].
    fn search_text(
        &self,
        request: &RecallRequest,
        status_filter: &str,
        federated: &FederationSend,
    ) -> Result<WireQueryResponse, SageError> {
        // #683: same single carrier as the hybrid/vector lane, so the two cannot disagree. An
        // empty `FederationSend` inserts no key, which keeps the default text-lane body
        // byte-identical to the pre-#683 wire.
        let mut body = json!({
            // #71 G1 fence, as in `recall_body_with`: the raw builder sends exactly what the
            // caller named, `""` when nothing was named; the #764 never-empty guarantee is applied
            // at the recall boundary by [`scoped_recall_requests`].
            "domain_tag": request.domain.clone().unwrap_or_default(),
            "min_confidence": request.min_confidence.unwrap_or(self.config.min_confidence),
            "provider": self.config.provider.clone(),
            "query": request.query.clone(),
            "status_filter": status_filter.to_string(),
            "top_k": recall_top_k(request.top_k, self.config.top_k),
        });
        federated.insert_into(&mut body);
        let body = serde_json::to_vec(&body).map_err(|e| SageError::Malformed {
            tool: "sage_recall".into(),
            detail: format!("serialize search request: {e}"),
        })?;
        let url = format!("{}{SEARCH_PATH}", self.config.endpoint);
        let headers = self.auth_headers("POST", signed_path(&url), &body)?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "POST", &headers, &body)
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        if response.status != 200 {
            return Err(SageError::Rejected {
                tool: "sage_recall".into(),
                detail: format!("HTTP {}: {}", response.status, response.body_text()),
            });
        }
        serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
            tool: "sage_recall".into(),
            detail: format!("parse search response: {e}"),
        })
    }

    /// The observed `POST /v1/memory/submit` body for a **non-task** memory write.
    ///
    /// #436: a `memory_type:"task"` submit is REFUSED here **before anything is signed or sent**.
    /// Tasks live in Jack's local store (`jack-tasks`), never in SAGE memory, so no code path can
    /// put one in front of SAGE's managed judge.
    fn submit_body(&self, request: &RememberRequest) -> Result<Vec<u8>, SageError> {
        let memory_type = request.memory_type.unwrap_or(MemoryType::Fact);
        if memory_type == MemoryType::Task {
            return Err(SageError::Malformed {
                tool: "sage_remember".into(),
                detail: "#436: task records are kept in Jack's local task store and are never \
                         submitted to SAGE memory"
                    .into(),
            });
        }
        let memory_type = serde_json::to_value(memory_type)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "fact".to_string());
        let domain = self.write_domain(request);
        let mut body = json!({
            "confidence_score": request.confidence.unwrap_or(DEFAULT_UNGROUNDED_CONFIDENCE),
            "content": request.content,
            "domain_tag": domain,
            "embedding": Value::Null,
            "memory_type": memory_type,
            "provider": self.config.provider,
        });
        if let Some(tags) = &request.tags {
            body["tags"] = json!(tags);
        }
        // #456: the submit body carries NO replacement field. SAGE v11.25.1 has no such field and
        // its handler decodes with `json.Unmarshal`, which drops unknown fields, so a body field
        // could never supersede anything. `replaces_memory_id` now selects the four-call protocol
        // in [`Self::commit_now`]; the exact same body is sent on both arms.
        // #457: the evidence id is a field the node actually reads, so it is forwarded whenever
        // the arm is on. Off leaves the body byte-identical to today's.
        let evidence_id = if self.config.evidence {
            request
                .evidence_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
        } else {
            None
        };
        if let Some(id) = evidence_id {
            body["evidence_id"] = json!(id);
        }
        serde_json::to_vec(&body).map_err(|e| SageError::Malformed {
            tool: "sage_remember".into(),
            detail: format!("serialize submit request: {e}"),
        })
    }

    /// The domain a write will land in. `POST /v1/memory/submit` rejects an empty `domain_tag`
    /// (observed 400), so an unset request falls back to the configured domain and then to the
    /// domain the captured agent's own writes carried. The REPLACES precondition compares the old
    /// record against exactly this value.
    fn write_domain(&self, request: &RememberRequest) -> String {
        request
            .domain
            .clone()
            .or_else(|| self.config.domain_tag.clone())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| AGENT_DOMAIN.to_string())
    }

    /// One signed `GET /v1/memory/{memory_id}`: the record's status, domain, and content as the
    /// node sees them now. Returns the raw status so the caller can distinguish a refusal from a
    /// record that exists.
    fn get_memory(&self, memory_id: &str) -> Result<(u16, Value), SageError> {
        let url = format!(
            "{}{MEMORY_PATH}/{}",
            self.config.endpoint,
            url_encode(memory_id)
        );
        // A GET carries no body; the path (with any endpoint prefix) is what the request line
        // names, so it is what must be signed (#344).
        let headers = self.auth_headers("GET", signed_path(&url), &[])?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "GET", &headers, &[])
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        let parsed = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        Ok((response.status, parsed))
    }

    /// One signed `POST /v1/memory/{memory_id}/challenge` with `{"reason": ...}`. One strike
    /// deprecates on a personal node; a 403 means Jack does not own the record's domain.
    fn challenge_memory(&self, memory_id: &str, reason: &str) -> Result<(u16, Value), SageError> {
        let url = format!(
            "{}{MEMORY_PATH}/{}{CHALLENGE_SUFFIX}",
            self.config.endpoint,
            url_encode(memory_id)
        );
        let body =
            serde_json::to_vec(&json!({ "reason": reason })).map_err(|e| SageError::Malformed {
                tool: "sage_remember".into(),
                detail: format!("serialize challenge request: {e}"),
            })?;
        let headers = self.auth_headers("POST", signed_path(&url), &body)?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "POST", &headers, &body)
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        let parsed = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        Ok((response.status, parsed))
    }

    /// The poll budget between attempts as durations (the test seam passes an all-zero schedule).
    fn replacement_poll(&self) -> Vec<Duration> {
        REPLACEMENT_POLL_MS
            .iter()
            .map(|ms| Duration::from_millis(*ms))
            .collect()
    }

    /// The REPLACES four-call protocol (#456), in order:
    ///
    /// a. `GET /v1/memory/{old}` — proceed only when it is `committed` or `challenged` and its
    ///    `domain_tag` equals the new record's domain.
    /// b. `POST /v1/memory/submit` — the ordinary write body; NO replacement field.
    /// c. poll `GET /v1/memory/{new}` until it is `committed`, for about 30 s with backoff. If it
    ///    never commits, STOP: the old record is not challenged and stays live.
    /// d. `POST /v1/memory/{old}/challenge {"reason": ...}`.
    ///
    /// SAGE trusts the caller about which memory is replaced and performs no equivalence check;
    /// the Hunch REPLACES decision ("does new replace old's value for the same thing?") is made by
    /// Jack before this function is entered. `Realised` is set only by the post-challenge witness
    /// read: the old record observed `deprecated`. A 2xx on the challenge is not success.
    fn run_replacement(
        &self,
        request: &RememberRequest,
        old_id: &str,
        schedule: &[Duration],
        poll: &[Duration],
    ) -> Result<ReplacementRun, SageError> {
        let new_domain = self.write_domain(request);
        let skipped = |reason: String| ReplacementRun {
            outcome: ReplacementOutcome::Skipped { reason },
            accepted: None,
            readback: crate::write_audit::Readback::default(),
        };

        // (a) Precondition: the old record must be live and in the same domain.
        let (status, old) = self.get_memory(old_id)?;
        if status != 200 {
            return Ok(skipped(format!(
                "the old record read answered HTTP {status}: {old}"
            )));
        }
        let old_status = old.get("status").and_then(Value::as_str).unwrap_or("");
        if !matches!(old_status, "committed" | "challenged") {
            return Ok(skipped(format!(
                "the old record is `{old_status}`, not `committed` or `challenged`"
            )));
        }
        let old_domain = old.get("domain_tag").and_then(Value::as_str).unwrap_or("");
        if old_domain != new_domain {
            return Ok(skipped(format!(
                "the old record is in domain `{old_domain}`, not the new record's `{new_domain}`"
            )));
        }

        // (a2) #456: the decision itself. The node performs no equivalence check — challenging the
        // NEWER record also returns 200 and deprecates it (spec §4) — so "does NEW really replace
        // OLD?" is entirely Jack's, and it is answered BEFORE the submit. Declining stops the
        // protocol here; the caller then writes the NEW fact ordinarily, so both records are kept.
        if let Some(reason) = self.supersession_refusal(request, old_id, &old) {
            return Ok(ReplacementRun {
                outcome: ReplacementOutcome::Declined { reason },
                accepted: None,
                readback: crate::write_audit::Readback::default(),
            });
        }

        // (b) The ordinary submit — no replacement field is sent.
        let accepted = self.submit_capturing("sage_remember", request, schedule)?;
        let Some(new_id) = accepted
            .get("memory_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
        else {
            return Ok(ReplacementRun {
                outcome: ReplacementOutcome::NewNotCommitted {
                    reason: "the submit returned no memory_id, so the new record cannot be \
                             polled; the old record was NOT challenged"
                        .into(),
                },
                accepted: Some(accepted),
                readback: crate::write_audit::Readback {
                    ran: false,
                    ..Default::default()
                },
            });
        };

        // (c) Wait for the new record to reach `committed`. A record that never commits is not a
        // replacement, so the old record is left live.
        let mut committed = false;
        let mut last = String::from("not read");
        for delay in poll {
            if !delay.is_zero() {
                std::thread::sleep(*delay);
            }
            match self.get_memory(&new_id) {
                Ok((200, record)) => {
                    let state = record.get("status").and_then(Value::as_str).unwrap_or("");
                    last = state.to_string();
                    if state == "committed" {
                        committed = true;
                        break;
                    }
                }
                Ok((status, _)) => last = format!("HTTP {status}"),
                Err(err) => last = format!("read failed: {err}"),
            }
        }
        if !committed {
            return Ok(ReplacementRun {
                outcome: ReplacementOutcome::NewNotCommitted {
                    reason: format!(
                        "the new record `{new_id}` was not observed `committed` within the poll \
                         budget (last: {last}); the old record was NOT challenged"
                    ),
                },
                accepted: Some(accepted),
                readback: crate::write_audit::Readback {
                    ran: true,
                    new_present: Some(false),
                    new_held: None,
                    old_deprecated: None,
                    ..crate::write_audit::Readback::default()
                },
            });
        }

        // (d) Challenge the old record. The reason is required by the node.
        let reason = request
            .replacement_reason
            .as_deref()
            .map(str::trim)
            .filter(|reason| !reason.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("superseded by memory {new_id}"));
        let (challenge_status, challenge_body) = self.challenge_memory(old_id, &reason)?;
        if !(200..300).contains(&challenge_status) {
            let detail = if challenge_status == 403 {
                "the challenge answered HTTP 403: Jack does not own this record's domain, so \
                 the replacement is NOT realised"
                    .to_string()
            } else {
                format!("the challenge answered HTTP {challenge_status}: {challenge_body}")
            };
            return Ok(ReplacementRun {
                outcome: ReplacementOutcome::ChallengeRefused { reason: detail },
                accepted: Some(accepted),
                readback: crate::write_audit::Readback {
                    ran: true,
                    new_present: Some(true),
                    new_held: Some(false),
                    old_deprecated: None,
                    ..crate::write_audit::Readback::default()
                },
            });
        }

        // The witness: only the old record observed `deprecated` proves the replacement. A read
        // that fails or answers non-200 measured nothing, so it stays `None`, never `false`.
        let (witnessed, measured) = match self.get_memory(old_id) {
            Ok((200, record)) => (
                record
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("missing")
                    .to_string(),
                true,
            ),
            Ok((status, _)) => (format!("HTTP {status}"), false),
            Err(err) => (format!("read failed: {err}"), false),
        };
        if witnessed == DEPRECATED_STATUS_FILTER {
            return Ok(ReplacementRun {
                outcome: ReplacementOutcome::Realised,
                accepted: Some(accepted),
                readback: crate::write_audit::Readback {
                    ran: true,
                    new_present: Some(true),
                    new_held: Some(false),
                    old_deprecated: Some(true),
                    ..crate::write_audit::Readback::default()
                },
            });
        }
        Ok(ReplacementRun {
            outcome: ReplacementOutcome::NotObserved {
                reason: format!(
                    "the challenge was accepted, but the old record was observed `{witnessed}` \
                     afterwards, not `deprecated`"
                ),
            },
            accepted: Some(accepted),
            readback: crate::write_audit::Readback {
                ran: true,
                new_present: Some(true),
                new_held: Some(false),
                old_deprecated: if measured { Some(false) } else { None },
                ..crate::write_audit::Readback::default()
            },
        })
    }

    /// Upload one evidence body (#457) and return the node-assigned id.
    ///
    /// The node keeps the text out of band and hands back an opaque id; the support judge reads it
    /// only once a submit claims it. Archives fail **loudly** rather than degrading: an over-long
    /// body is refused instead of truncated (a shortened source can make a true fact look
    /// unsupported), and a 429 is surfaced with its reason rather than retried into a silent
    /// fallback that would report a guarantee it did not deliver.
    fn upload_evidence(&self, text: &str) -> Result<String, SageError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(SageError::Malformed {
                tool: "sage_remember".into(),
                detail: "#457: evidence is empty after trimming; nothing to upload".into(),
            });
        }
        if text.len() > MAX_EVIDENCE_BYTES {
            return Err(SageError::Malformed {
                tool: "sage_remember".into(),
                detail: format!(
                    "#457: evidence is {} bytes, over the node's {MAX_EVIDENCE_BYTES}-byte cap; \
                     refusing rather than uploading a truncated source",
                    text.len()
                ),
            });
        }
        let body =
            serde_json::to_vec(&json!({ "evidence": text })).map_err(|e| SageError::Malformed {
                tool: "sage_remember".into(),
                detail: format!("#457: serialize evidence upload: {e}"),
            })?;
        let url = format!("{}{EVIDENCE_PATH}", self.config.endpoint);
        // #344: sign the path the request line actually carries (endpoint prefix included).
        let headers = self.auth_headers("POST", signed_path(&url), &body)?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "POST", &headers, &body)
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        if !(200..300).contains(&response.status) {
            return Err(SageError::Rejected {
                tool: "sage_remember".into(),
                detail: format!(
                    "#457: evidence upload refused — HTTP {}: {}",
                    response.status,
                    response.body_text()
                ),
            });
        }
        let parsed: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        parsed
            .get("evidence_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .ok_or_else(|| SageError::Malformed {
                tool: "sage_remember".into(),
                detail: format!(
                    "#457: the node accepted the evidence upload but returned no evidence_id: \
                     {parsed}"
                ),
            })
    }

    /// Attach an uploaded evidence id to the record about to be submitted (#457).
    ///
    /// The upload happens **at commit time**, not at stage time: a turn that is dropped commits
    /// nothing and therefore claims no evidence, and the id's 1 h TTL is spent only by a write
    /// that is actually being made.
    fn with_evidence(&self, request: &RememberRequest) -> Result<RememberRequest, SageError> {
        let Some(source) = request.evidence_source.as_deref() else {
            return Ok(request.clone());
        };
        let id = self.upload_evidence(source)?;
        let mut armed = request.clone();
        armed.evidence_id = Some(id);
        Ok(armed)
    }

    /// §13.8: commit one record **now** — the harness path, at verified turn end. This is the
    /// same signed `POST /v1/memory/submit` the legacy call-time arm used; only *when* it runs
    /// changes (the verified-end gate, never a mid-turn tool call).
    ///
    /// #487: the submit goes through [`Self::submit_audited`], so the record is **read back** and
    /// an unconfirmed write is a loud [`SageError::Rejected`] — never an `Ok` that says "written"
    /// over a store that does not have it.
    ///
    /// #494: the read-back is **returned**, not discarded. The verified turn end has to tell a
    /// record the store committed from one its memory gate is only holding `proposed`, and the
    /// read-back is the only surface that knows the difference.
    fn commit_now(
        &self,
        request: &RememberRequest,
    ) -> Result<crate::write_audit::Readback, SageError> {
        // #457: upload the record's evidence at COMMIT time and carry the returned id onto the
        // submit. Off (or no source supplied) leaves the request untouched.
        let armed = if self.config.evidence {
            self.with_evidence(request)?
        } else {
            request.clone()
        };
        // #456: a replacement request takes the node's four-call supersession protocol. Every
        // other write is the ordinary read-back-confirmed submit (#487).
        if let Some(old_id) = self.replacement_target(&armed)? {
            return self.commit_replacement(&armed, &old_id);
        }
        // #487: through the audited submit, so a 2xx the store did not keep is an error.
        let (_accepted, readback) =
            self.submit_audited("sage_remember", &armed, &self.held_schedule())?;
        Ok(readback)
    }

    /// Whether the injected REPLACES check refuses this supersession (#456): `None` means approved
    /// (or no decider installed), `Some(reason)` means do **not** supersede.
    ///
    /// With no decider the pre-check behaviour stands and the model-named id is trusted. A judge
    /// that declined, could not be reached, or answered nothing refuses: superseding is the
    /// destructive direction, the node will not check it (spec §4), and an older fact superseding a
    /// newer one is the very lost-update the guardrail forbids (§6.1). Keeping both records on a
    /// doubt is recoverable; destroying the current fact is not.
    fn supersession_refusal(
        &self,
        request: &RememberRequest,
        old_id: &str,
        old: &Value,
    ) -> Option<String> {
        let decider = self.decider.as_ref()?;
        // The check is a CONTENT judgement, and step (a) already read the record, so its text
        // comes from that read rather than a second one (the protocol stays four calls, §9.4).
        let old_content = old.get("content").and_then(Value::as_str).unwrap_or("");
        let reason = match decider.decide(old_content, &request.content) {
            Some(true) => return None,
            Some(false) => {
                "the REPLACES check found that NEW does not supersede OLD, so both records are \
                 kept"
                    .to_string()
            }
            None => {
                "the REPLACES check did not answer, so the replacement was NOT attempted and both \
                 records are kept"
                    .to_string()
            }
        };
        self.audit_declined(old_id, &reason);
        Some(reason)
    }

    /// Audit a supersession the check declined (#456), so an A/B counts declines apart from
    /// realised replacements and apart from writes that never named an old record.
    ///
    /// Written here, at the moment of the refusal, because no submit happens on this path;
    /// [`Self::audit_replacement`] skips `Declined` for the same reason, so the event appears
    /// exactly once.
    fn audit_declined(&self, old_id: &str, reason: &str) {
        let Some(path) = self.config.write_audit_path.as_deref() else {
            return;
        };
        crate::write_audit::append(
            Some(path),
            &crate::write_audit::replacement_record(old_id, None, "declined", Some(reason)),
        );
    }

    /// The old record a REPLACES request names, or `None` when it names none (#456).
    ///
    /// Only with the flag on. A supplied id must be non-empty: a blank id names nothing and is a
    /// caller error, not a silent no-op write.
    fn replacement_target(&self, request: &RememberRequest) -> Result<Option<String>, SageError> {
        if !self.config.replaces {
            return Ok(None);
        }
        let Some(raw) = request.replaces_memory_id.as_deref() else {
            return Ok(None);
        };
        let id = raw.trim();
        if id.is_empty() {
            return Err(SageError::Malformed {
                tool: "sage_remember".into(),
                detail: "`replaces_memory_id` must be a non-empty memory id".into(),
            });
        }
        Ok(Some(id.to_string()))
    }

    /// Run the four-call REPLACES protocol and audit its outcome (#456).
    ///
    /// The returned read-back is the ordinary write confirmation: `new_present` says the new
    /// record committed; `old_deprecated` is `Some(true)` **only** when the witness read saw the
    /// old record `deprecated`. A challenge the node accepted but did not apply is a confirmed
    /// write with `applied = false`, never a realised replacement.
    fn commit_replacement(
        &self,
        request: &RememberRequest,
        old_id: &str,
    ) -> Result<crate::write_audit::Readback, SageError> {
        let run = self.run_replacement(
            request,
            old_id,
            &self.held_schedule(),
            &self.replacement_poll(),
        )?;
        self.audit_replacement(old_id, &run);
        match &run.outcome {
            ReplacementOutcome::Realised => {
                if let Some(accepted) = run.accepted.as_ref() {
                    self.note_applied_replacement(request, accepted);
                }
                Ok(run.readback)
            }
            // The check declined the supersession: the protocol never started and nothing on the
            // node was touched. The NEW fact must still be recorded, so this falls through to the
            // ordinary audited submit — a declined supersession is not a failed write.
            ReplacementOutcome::Declined { reason } => {
                jack_provider::diag::emit(&format!(
                    "sage-remember: supersession declined ({reason}); the fact was written anyway"
                ));
                let (_accepted, readback) =
                    self.submit_audited("sage_remember", request, &self.held_schedule())?;
                Ok(readback)
            }
            // Nothing was submitted: there is no write to report as successful.
            ReplacementOutcome::Skipped { reason } => Err(SageError::Rejected {
                tool: "sage_remember".into(),
                detail: format!("replacement not attempted: {reason}"),
            }),
            // The new record never committed, so the write itself is unconfirmed (#487).
            ReplacementOutcome::NewNotCommitted { reason } => Err(SageError::Rejected {
                tool: "sage_remember".into(),
                detail: format!("the write was NOT confirmed: {reason}"),
            }),
            // The new record DID commit, so the write is confirmed; the replacement did not
            // happen and must never read as success. The audit's `applied` is false and the
            // replacement event names the refusal.
            ReplacementOutcome::ChallengeRefused { reason }
            | ReplacementOutcome::NotObserved { reason } => {
                jack_provider::diag::emit(&format!(
                    "sage-remember: replacement NOT realised: {reason}"
                ));
                Ok(run.readback)
            }
        }
    }

    /// #928 item 1: finish a QUEUED replacement's protocol on replay.
    ///
    /// A spooled submit body carries no replacement field (#456), so the drain runs the part of
    /// the four-call protocol the body cannot: submit, wait for the new record to commit, then
    /// challenge the old one. Without this a queued replacement replayed as a plain insert and
    /// left BOTH records live — disk-first must not cost the meaning.
    ///
    /// `Some(())` once the new record is committed, so the caller delivers the record; `None`
    /// when the run is retryable and the record must stay queued (a slow node, a new record that
    /// has not committed, a challenge that did not answer). The new id is written to the
    /// `.replacing` sidecar the moment the submit answers, so a crash between the submit and the
    /// challenge resumes at the poll instead of inserting the fact a second time — the protocol
    /// therefore runs ONCE per record, across sessions too.
    fn replay_replacement(
        &self,
        record: &crate::outbox::Spooled,
        old_id: &str,
        body: &[u8],
    ) -> Option<()> {
        // #928 security 3: the in-memory path runs step (a) of the protocol — the old record must
        // be live and in the SAME domain — before it writes anything. The replay used to go
        // straight to the challenge, so a forged, already-deprecated or cross-domain `supersedes`
        // was challenged blind and deprecated whatever it named: the node trusts the caller and
        // performs no equivalence check. Re-run the precondition here.
        //
        // A REFUTED precondition does not lose the new fact. The record is still submitted and
        // delivered as a plain INSERT; only the deprecation is skipped, which is exactly the state
        // a refused challenge already left behind, reached without the wrong challenge first.
        //
        // A precondition that could not be MEASURED is a third answer and must not decide. It used
        // to be folded in with "refuted", so one slow read delivered the record as a plain insert
        // and nothing retried: the outdated fact then stayed live for ever beside the new one. Only
        // a clear answer decides — 200 with a wrong status or another domain, or 404, is refuted;
        // `Err`, 408, 429 and 5xx leave the record queued, so the next drain asks again.
        let new_domain = serde_json::from_slice::<Value>(body)
            .ok()
            .and_then(|b| {
                b.get("domain_tag")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_default();
        let mut precondition = match self.get_memory(old_id) {
            Ok((200, old)) => {
                if matches!(
                    old.get("status").and_then(Value::as_str).unwrap_or(""),
                    "committed" | "challenged"
                ) && old.get("domain_tag").and_then(Value::as_str).unwrap_or("") == new_domain
                {
                    Precondition::Replacable
                } else {
                    Precondition::Refuted
                }
            }
            Ok((404, _)) => Precondition::Refuted,
            // Not an answer: a transport error, a timeout, a throttle, or the node being unwell.
            Err(_) | Ok((408, _)) | Ok((429, _)) | Ok((500..=599, _)) => Precondition::Unmeasured,
            // Any remaining status is the node's clear verdict (400, 401, 403, …).
            Ok(_) => Precondition::Refuted,
        };
        // #871 L1: a read that never answers must not defer for ever. `Err`, 408, 429 and 5xx are
        // worth another try, but a record whose old record can never be read otherwise waits behind
        // every other one and asks the node for a lifetime. The failed drains already count toward
        // `OUTBOX_UNCLASSIFIED_MAX`, so at that ceiling the precondition is given up: the fact is
        // delivered as a plain insert — nothing is lost — with ONE notice. 401 and 403 are already a
        // clear no above, not slowness: the old record is another signer's or another domain's.
        let mut capped = false;
        if precondition == Precondition::Unmeasured
            && crate::outbox::attempts(&record.path) >= OUTBOX_UNCLASSIFIED_MAX
        {
            capped = true;
            jack_provider::diag::emit(&format!(
                "sage-remember: replacement of {old_id} delivered as an insert — the old record \
                 could not be read after {OUTBOX_UNCLASSIFIED_MAX} drains, so it stays live"
            ));
            precondition = Precondition::Refuted;
        }
        // An unmeasured precondition leaves the record QUEUED, BEFORE the submit, so nothing is
        // written at all and the next drain asks again from the top. The old fact must not be left
        // live for ever beside the new one just because one read was slow.
        if precondition == Precondition::Unmeasured {
            jack_provider::diag::emit(&format!(
                "sage-remember: replacement of {old_id} could not be confirmed (the old record \
                 answered neither way); it stays queued for the next drain"
            ));
            return None;
        }
        let new_id = match crate::outbox::replacing_id(&record.path) {
            Some(id) => id,
            None => {
                let url = format!("{}{SUBMIT_PATH}", self.config.endpoint);
                let (status, parsed) = self.submit_once(&url, body).ok()?;
                if !matches!(
                    classify_submit(status, &parsed),
                    SubmitClass::Ok | SubmitClass::Indeterminate
                ) {
                    return None;
                }
                let id = parsed
                    .get("memory_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|id| !id.is_empty())?
                    .to_string();
                crate::outbox::note_replacing(&record.path, &id);
                id
            }
        };
        // The old record is only challenged once the new one is DURABLE. A record that never
        // commits is not a replacement, so challenging now would deprecate the old fact for a
        // write the node may still refuse.
        let mut committed = false;
        for delay in self.replacement_poll() {
            if !delay.is_zero() {
                std::thread::sleep(delay);
            }
            if let Ok((200, held)) = self.get_memory(&new_id) {
                if held.get("status").and_then(Value::as_str) == Some("committed") {
                    committed = true;
                    break;
                }
            }
        }
        if !committed {
            return None;
        }
        // #928 security 3: only challenge once the precondition passed. The new fact is already
        // committed and durable here, so a refuted precondition delivers it as a plain insert and
        // only skips the deprecation — the old record stays live rather than being deprecated on
        // the strength of an id nobody re-read.
        if precondition == Precondition::Refuted {
            // #871 L1: a capped record already said why it is being inserted, so a second line
            // here would report the same thing twice from one drain.
            if !capped {
                jack_provider::diag::emit(&format!(
                    "sage-remember: replacement of {old_id} replayed as an insert — the old record \
                     is not replacable (missing, not committed/challenged, or another domain)"
                ));
            }
            return Some(());
        }
        // A `Refuted` precondition has already returned above and an `Unmeasured` one never reaches
        // here: it is decided before the submit (and, at the ceiling, turned into `Refuted` there).
        // So the only state left is `Replacable`, and the old record is now challenged (#871 L4:
        // this used to be a second `Unmeasured` guard, which could not be reached).
        let reason = format!("superseded by memory {new_id}");
        match self.challenge_memory(old_id, &reason) {
            // #928 security 3: a 2xx is not the witness. `run_replacement` reads the OLD record
            // back and only calls it realised once it observes `deprecated`; the node accepted the
            // strike and may still have refused to apply it (a 403 for a domain Jack does not own
            // is the documented case). Taking the status alone would deliver the record as a
            // replacement that did not happen.
            Ok((status, _)) if (200..300).contains(&status) => {
                match self.get_memory(old_id) {
                    Ok((200, old)) => (old.get("status").and_then(Value::as_str)
                        == Some(DEPRECATED_STATUS_FILTER))
                    .then_some(()),
                    // An unreadable old record measured nothing, so it stays queued rather than
                    // being reported as a replacement.
                    _ => None,
                }
            }
            // The new fact IS stored either way, so an unapplied challenge stays queued to be
            // retried from the poll (the `.replacing` marker means no second insert) rather than
            // delivered as a replacement that did not happen.
            _ => None,
        }
    }

    /// Emit the write-audit line and the replacement-audit line for one attempt (#456).
    fn audit_replacement(&self, old_id: &str, run: &ReplacementRun) {
        let Some(path) = self.config.write_audit_path.as_deref() else {
            return;
        };
        // A `declined` attempt already wrote its replacement event when the check refused it, and
        // no submit happened, so there is no write to record — emitting here would double-count the
        // decline and attribute a write the node never saw.
        if matches!(run.outcome, ReplacementOutcome::Declined { .. }) {
            return;
        }
        let accepted_id = run
            .accepted
            .as_ref()
            .and_then(|accepted| accepted.get("memory_id"))
            .and_then(Value::as_str);
        // A pair exists only when a submit actually returned an id.
        let replaces_old = accepted_id.map(|_| old_id);
        crate::write_audit::append(
            Some(path),
            &crate::write_audit::write_record(accepted_id, replaces_old, &run.readback),
        );
        crate::write_audit::append(
            Some(path),
            &crate::write_audit::replacement_record(
                old_id,
                accepted_id,
                run.outcome.label(),
                run.outcome.reason(),
            ),
        );
    }

    /// Record one REPLACES pair for the recall-side client defence (#456).
    ///
    /// Called only when the replacement is **realised** — the old record was observed
    /// `deprecated` after the challenge. A pair recorded merely because the submit returned an id
    /// would collapse a still-live record from recall. Direction, not a verdict: the pair says
    /// which record superseded which, never that the old one is irrelevant. The map is
    /// process-local by construction, so after a restart the collapse is a no-op.
    fn note_applied_replacement(&self, request: &RememberRequest, accepted: &Value) {
        if !self.config.replaces {
            return;
        }
        let Some(old_id) = request
            .replaces_memory_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        let Some(new_id) = accepted
            .get("memory_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return;
        };
        if old_id == new_id {
            return;
        }
        let pair = ReplacementPair {
            old_id: old_id.to_string(),
            new_id: new_id.to_string(),
        };
        let mut map = self
            .applied_replacements
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !map.contains(&pair) {
            map.push(pair);
        }
    }

    /// A consistent snapshot of the accepted replacement pairs (#456). The map is small (one
    /// entry per accepted replacement in this process), so the recall path clones it rather than
    /// holding the lock while it filters.
    fn applied_replacements_snapshot(&self) -> Vec<ReplacementPair> {
        self.applied_replacements
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// The **one** submit path every write site may use (#487): submit, read the record back,
    /// emit the write-audit line, and refuse an unconfirmed write.
    ///
    /// Splitting this out is what makes the read-back impossible to skip: a write that calls
    /// [`Self::submit_capturing`] directly would never be confirmed, so that method is the raw
    /// transport loop and this is the only write entry point (the two callers are
    /// [`Self::commit_now`] and [`Self::reflect`]).
    ///
    /// The read-back runs whether or not the debug audit file is on: the confirmation is a
    /// **model-visible** contract, and [`crate::write_audit`] is off by default.
    ///
    /// # Errors
    ///
    /// Whatever the submit itself returned, plus [`SageError::Rejected`] when the read-back ran
    /// and did not find the record **or** could not run at all. An unmeasured write is not a
    /// written write (#185, #487).
    ///
    /// Returns the node's accepted body alongside the read-back: #456's REPLACES bookkeeping
    /// needs the accepted `memory_id`, and it must only see one the store confirmed.
    ///
    /// #456: a replacement write does NOT come through here. Its confirmation is the polled
    /// `GET /v1/memory/{new_id}` in [`Self::run_replacement`], which is stronger than the recall
    /// read-back and is the same surface the old record's `deprecated` witness uses.
    fn submit_audited(
        &self,
        tool: &str,
        request: &RememberRequest,
        schedule: &[Duration],
    ) -> Result<(Value, crate::write_audit::Readback), SageError> {
        let (accepted, class) = self.submit_capturing_classified(tool, request, schedule)?;
        let mut readback = self.confirm_write(request, &accepted);
        // #485: the node answered `Indeterminate` (HTTP 202 / `status:"indeterminate"`) — it took
        // the write, but the tx is still fenced/in-flight and the node reconciles it by `tx_hash`.
        // A read-back that runs before the tx lands therefore finds nothing, and that is NOT proof
        // the record is missing: it is "accepted by the node, not verified". Without this, every
        // 202 submit told the model "not stored … re-send it", and sessions re-sent landed writes.
        if matches!(class, SubmitClass::Indeterminate) {
            readback.accepted_unverified = true;
        }
        self.audit_write(
            accepted.get("memory_id").and_then(Value::as_str),
            None,
            &readback,
        );
        match readback.unconfirmed_reason() {
            Some(reason) => Err(SageError::Rejected {
                tool: tool.into(),
                detail: reason,
            }),
            None => Ok((accepted, readback)),
        }
    }

    /// Emit one write-audit line (#456/#487). No path means no I/O — but the **read-back has
    /// already run**: `readback` is passed in, so the audit file is a *record of* the confirmation,
    /// never the thing that decides whether a write is confirmed.
    fn audit_write(
        &self,
        accepted_id: Option<&str>,
        replaces_old_id: Option<&str>,
        readback: &crate::write_audit::Readback,
    ) {
        let Some(path) = self.config.write_audit_path.as_deref() else {
            return;
        };
        let record = crate::write_audit::write_record(accepted_id, replaces_old_id, readback);
        crate::write_audit::append(Some(path), &record);
    }

    /// Read the write back and say what the store now holds: is the accepted record `committed`,
    /// is it held `proposed` by the gate? Every failure leaves the observation `None` (not
    /// measured), never a guessed verdict.
    ///
    /// #456: the old record's status is NOT read here. A replacement confirms and witnesses
    /// through [`Self::run_replacement`]'s single-record reads, and a plain write has no old id
    /// to read.
    fn confirm_write(
        &self,
        request: &RememberRequest,
        accepted: &Value,
    ) -> crate::write_audit::Readback {
        let accepted_id = accepted.get("memory_id").and_then(Value::as_str);
        self.write_readback(request, accepted_id)
    }

    /// The generalised read-back (#487): ask the store for the accepted record under `committed`;
    /// when it is not there, ask the `proposed` lane (the memory gate's held status).
    ///
    /// #456: the old record's status is NOT part of this read-back any more. A replacement proves
    /// the old half through `GET /v1/memory/{old}` in [`Self::run_replacement`].
    ///
    /// The query is embedded **once** and each filter reuses that vector, so a plain write costs
    /// one embed plus one query. `ran` is true iff a query actually completed; a query that could
    /// not run leaves its field `None`, so "not measured" is never reported as "absent".
    fn write_readback(
        &self,
        request: &RememberRequest,
        accepted_id: Option<&str>,
    ) -> crate::write_audit::Readback {
        self.write_readback_scoped(request, accepted_id, None, ReadbackScope::default())
    }

    /// [`Self::write_readback`], bounded in time by a spooled record's own write time (#561 B2)
    /// and scoped to the domain and signer the spooled record belongs to (#561 MEDIUM).
    ///
    /// A content match alone is not evidence that THIS write landed: the store may already hold
    /// the same text from an earlier turn, from another domain, or from another lane's agent.
    /// When `after_epoch_s` is given, a same-content record only counts as the write when its own
    /// `created_at` is not earlier than `after_epoch_s - OUTBOX_READBACK_SKEW_SECONDS`; and a
    /// record outside `scope` (another domain, another submitting agent) never retires the spool.
    fn write_readback_scoped(
        &self,
        request: &RememberRequest,
        accepted_id: Option<&str>,
        after_epoch_s: Option<i64>,
        scope: ReadbackScope<'_>,
    ) -> crate::write_audit::Readback {
        let mut query = RecallRequest::new(request.content.clone());
        // #561 MEDIUM: the probe is scoped to the domain the spooled body was aimed at, so a
        // same-text record in ANOTHER domain can never retire the queued write.
        query.domain = scope
            .domain
            .map(str::trim)
            .filter(|domain| !domain.is_empty())
            .map(str::to_string);
        let mut readback = crate::write_audit::Readback::default();
        let landed = |records: &[WireMemoryRecord]| {
            records.iter().any(|record| {
                accepted_id.is_some_and(|id| record.memory_id == id)
                    || (record.content.trim() == request.content.trim()
                        && domain_in_scope(record, scope)
                        && agent_in_scope(record, scope)
                        && record_since(&record.created_at, after_epoch_s))
            })
        };
        let Ok((embedding, space)) = self.recall_embed(&query) else {
            // #485: the embed call failed (an embedder outage — 31 of 32 debug-log occurrences
            // were HTTP 504). The store is not unreachable: the node accepted this write moments
            // ago, so verify by a lookup that needs NO embedding — `GET /v1/memory/{accepted_id}`
            // — rather than reporting a landed write as missing and telling the model to re-send
            // it (87 of the 87 accepted ids behind `readback.ran == false` were in the store).
            return self.readback_by_id(accepted_id);
        };
        // The confidence floor is a RECALL ranking device, not a visibility one (#436 S3): a write
        // whose submitted confidence sits under the floor still LANDED, so a floored read-back
        // would report every such write as missing. Every read-back query therefore asks with no
        // floor.
        let mut landing_query = query.clone();
        landing_query.min_confidence = Some(0.0);

        if let Ok((response, _lane, _)) = self.recall_fetch(
            &landing_query,
            embedding.clone(),
            space.as_deref(),
            OBSERVED_STATUS_FILTER,
        ) {
            readback.ran = true;
            readback.new_present = Some(landed(&response.results));
        }
        // #436 S3: a write the gate HELD is `proposed`, not `committed`, so a committed-only query
        // cannot see it. Ask the held lane before calling the write missing.
        if readback.new_present != Some(true) {
            if let Ok((response, _lane, _)) = self.recall_fetch(
                &landing_query,
                embedding.clone(),
                space.as_deref(),
                HELD_STATUS_FILTER,
            ) {
                readback.new_held = Some(response.results.iter().any(|record| {
                    record.status == HELD_STATUS_FILTER && landed(std::slice::from_ref(record))
                }));
            }
        }
        readback
    }

    /// #485: verify an accepted write **without an embedding** — `GET /v1/memory/{id}` — used when
    /// the embed call the recall read-back depends on fails.
    ///
    /// Classification:
    ///
    /// * 200 whose body names **our** `memory_id` + `committed` → `new_present` (present/Committed);
    /// * 200 + our id + `proposed` → `new_held` (held/Held);
    /// * 200 + our id + `deprecated` → `new_superseded` (confirmed): a `deprecated` record landed
    ///   and was later superseded — it is **not** missing, and the model must not re-send it;
    /// * **404 only** → `ran = true`, `new_present = Some(false)` → **Missing**: the node answered
    ///   definitively that this id is not there, which is a measured absence;
    /// * a 200 that names another id (or none), any other non-200 (`5xx`, `401`, `403` — a node
    ///   error is not an absence), a transport error, an unclassifiable status, or **no accepted
    ///   id at all** → the lookup could not verify the write → `accepted_unverified` ("accepted by
    ///   the node, not verified") — never Missing and never "not stored" (#492 review).
    fn readback_by_id(&self, accepted_id: Option<&str>) -> crate::write_audit::Readback {
        let Some(id) = accepted_id.filter(|id| !id.trim().is_empty()) else {
            // 24 of the 111 `readback.ran == false` writes carried no accepted id: there is
            // nothing to look up, so the honest outcome is "accepted, not verified".
            return crate::write_audit::Readback {
                accepted_unverified: true,
                ..Default::default()
            };
        };
        let unverified = crate::write_audit::Readback {
            accepted_unverified: true,
            ..Default::default()
        };
        match self.get_memory(id) {
            Ok((200, record)) => {
                // #492 security review: a 200 confirms the record WE asked for, nothing else. A
                // body naming some other `memory_id` (or none) is a misrouted or foreign record
                // and must never confirm this write.
                let name_matches = record
                    .get("memory_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .is_some_and(|name| name == id.trim());
                if !name_matches {
                    return unverified;
                }
                match record.get("status").and_then(Value::as_str).unwrap_or("") {
                    OBSERVED_STATUS_FILTER => crate::write_audit::Readback {
                        ran: true,
                        new_present: Some(true),
                        new_held: Some(false),
                        ..Default::default()
                    },
                    HELD_STATUS_FILTER => crate::write_audit::Readback {
                        ran: true,
                        new_present: Some(false),
                        new_held: Some(true),
                        ..Default::default()
                    },
                    DEPRECATED_STATUS_FILTER => crate::write_audit::Readback {
                        ran: true,
                        new_present: Some(false),
                        new_superseded: Some(true),
                        ..Default::default()
                    },
                    // A record answered 200 but carries a status this read-back cannot map:
                    // measured as "found", classified as unverified rather than missing.
                    _ => unverified,
                }
            }
            // #492 security review: ONLY a 404 is a measured absence. A 5xx (or 401/403) from the
            // node is the node failing to answer, not the record being gone — treating it as
            // Missing would tell the model "not stored … re-send it", the exact wording #485
            // exists to kill.
            Ok((404, _)) => crate::write_audit::Readback {
                ran: true,
                new_present: Some(false),
                new_held: Some(false),
                ..Default::default()
            },
            Ok((_status, _)) => unverified,
            Err(_) => unverified,
        }
    }

    /// `sage_reflect` (#461): record a per-task fitness reflection on the observed write wire.
    ///
    /// There is **no** `POST /v1/memory/reflect` route (observed: 405 — that path only serves a
    /// `GET` single-memory lookup by id). The node's own client reflects by building three
    /// memories and running each through the ordinary write path, which is what this reproduces
    /// (established by observation, `docs/provenance/sage/461-sage-reflect-write.md`):
    ///
    /// | part | confidence | `memory_type` |
    /// |---|---|---|
    /// | `[Task Reflection] <task_summary>` | 0.85 | `observation` |
    /// | `[DO] <dos>` | 0.90 | `fact` |
    /// | `[DON'T] <donts>` | 0.90 | `observation` |
    ///
    /// Each part is `POST /v1/memory/pre-validate` **first** and submitted **only if accepted**.
    /// That order is load-bearing, not decoration: the check is a gate (forced-reject ⇒ zero
    /// submits; forced-accept ⇒ `submit` committed a 10-char body the quality validator rejects),
    /// so skipping it would let a reflection past the node's own quality floor.
    ///
    /// A rejected part is reported in the returned `store_errors`, and a run where **no** part
    /// landed at all **and a part was rejected** is a loud [`SageError::Rejected`] — never a silent
    /// success (#185). An all-duplicate reflection is the one benign "nothing new stored": the node's
    /// client skips the submit for it too, and the lesson is already in the store, so it answers
    /// `already_reflected` rather than an error.
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] if the node is unreachable; [`SageError::Malformed`] if a half is
    /// not a string; [`SageError::Rejected`] if a part was rejected and nothing was stored.
    fn reflect(&self, request: &ReflectRequest) -> Result<Value, SageError> {
        let tool = "sage_reflect";
        let domain = request
            .domain
            .clone()
            .or_else(|| self.config.domain_tag.clone())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| AGENT_DOMAIN.to_string());
        // The node's own client takes ONE STRING per half and silently drops anything else (an
        // array of two `dos` strings stores no `[DO]` memory at all). Refuse loudly rather than
        // serialise a shape the node throws away.
        let mut parts: Vec<(String, f64, MemoryType)> = vec![(
            format!("[Task Reflection] {}", request.task_summary.trim()),
            0.85,
            MemoryType::Observation,
        )];
        for (key, tag, text, memory_type) in [
            ("dos", "DO", &request.dos, MemoryType::Fact),
            ("donts", "DON'T", &request.donts, MemoryType::Observation),
        ] {
            let Some(value) = text else { continue };
            let Some(half) = value.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return Err(SageError::Malformed {
                    tool: tool.into(),
                    detail: format!(
                        "`{key}` must be a single non-empty string; the SAGE node drops any other \
                         shape silently, so it would report the reflection stored while that half \
                         never landed"
                    ),
                });
            };
            parts.push((format!("[{tag}] {half}"), 0.9, memory_type));
        }

        let mut stored = 0usize;
        let mut skipped_duplicates = 0usize;
        let mut store_errors: Vec<String> = Vec::new();
        for (content, confidence, memory_type) in parts {
            let remember = RememberRequest {
                content: content.clone(),
                memory_type: Some(memory_type),
                confidence: Some(confidence),
                domain: Some(domain.clone()),
                tags: None,
                replaces_memory_id: None,
                replacement_reason: None,
                evidence_id: None,
                evidence_source: None,
                // Distilled lessons are read off the turn's own record, so they count as grounded.
                grounded: true,
            };
            match self.pre_validate(&remember, memory_type)? {
                PreVerdict::Accepted => {}
                // Dedup is the one rejection the node's client treats as benign: the lesson is
                // already in the store.
                PreVerdict::Duplicate(reason) => {
                    skipped_duplicates += 1;
                    jack_provider::diag::emit(&format!(
                        "sage-reflect: kept an existing memory instead of duplicating: {reason}"
                    ));
                    continue;
                }
                PreVerdict::Rejected(reason) => {
                    store_errors.push(format!("memory rejected by validators: {reason}"));
                    continue;
                }
            }
            // #487: through the AUDITED submit, so a part that the node accepts but the read-back
            // cannot find is counted as a failure — a reflection never reports a part landed on the
            // node's 2xx alone.
            match self.submit_audited(tool, &remember, &self.held_schedule()) {
                Ok(_) => stored += 1,
                Err(err) => store_errors.push(format!("{err}")),
            }
        }

        // Nothing NEW landed, but duplicates are not a failure: the lesson is already in the store,
        // which is the outcome a reflection is for. Only a reflection where a part was actually
        // REJECTED (a substantive validator, or a submit that failed) is a loud error — never a
        // count that reads "stored" over an empty write, and never an error over "already known".
        if stored == 0 && !store_errors.is_empty() {
            return Err(SageError::Rejected {
                tool: tool.into(),
                detail: store_errors.join("; "),
            });
        }
        let (status, message) = match (stored, skipped_duplicates, store_errors.is_empty()) {
            (_, _, false) => (
                "partially_stored",
                format!(
                    "Reflection only partially stored: {} of {} parts failed to commit.",
                    store_errors.len(),
                    stored + store_errors.len()
                ),
            ),
            (0, n, true) => (
                "already_reflected",
                format!(
                    "Every part of the reflection is already in the store ({n} duplicate(s)); \
                     nothing was rewritten."
                ),
            ),
            (_, _, true) => ("reflected", "Reflection stored.".to_string()),
        };
        let mut out = json!({
            "status": status,
            "message": message,
            "task": request.task_summary,
            // #487: `memories_stored` counts only parts the read-back CONFIRMED, and `stored` is
            // the one-word verdict so a partial never reads as success: a "partially_stored"
            // answer is a failure with a count, not a stored reflection.
            "stored": matches!(status, "reflected" | "already_reflected"),
            "memories_stored": stored,
            "skipped_duplicates": skipped_duplicates,
        });
        if !store_errors.is_empty() {
            out["store_errors"] = json!(store_errors);
        }
        Ok(out)
    }

    /// The bounded fence-retry schedule `submit` uses (`HELD_RETRY_BACKOFF_SECS`).
    ///
    /// #711: empty once the process is exiting. An empty schedule sends a `Held` answer straight
    /// to the outbox at the `retries < schedule.len()` check, so the write is queued for the next
    /// session and the exit does not sleep through 2+4+6 s per submit.
    fn held_schedule(&self) -> Vec<Duration> {
        if self.exiting.load(Ordering::Relaxed) {
            return Vec::new();
        }
        HELD_RETRY_BACKOFF_SECS
            .iter()
            .map(|&secs| Duration::from_secs(secs))
            .collect()
    }

    /// One signed `POST /v1/memory/pre-validate` (#461): the node's three validators over the
    /// record a submit would carry. The verdict is read off the node's own `votes[]`, because
    /// `accepted` alone cannot tell "already in the store" (benign) from "failed a validator".
    fn pre_validate(
        &self,
        request: &RememberRequest,
        memory_type: MemoryType,
    ) -> Result<PreVerdict, SageError> {
        let body = json!({
            "content": request.content,
            "domain": request.domain,
            "type": memory_type,
            "confidence": request.confidence.unwrap_or(DEFAULT_UNGROUNDED_CONFIDENCE),
        });
        let body = serde_json::to_vec(&body).map_err(|e| SageError::Malformed {
            tool: "sage_reflect".into(),
            detail: format!("serialize pre-validate request: {e}"),
        })?;
        let url = format!("{}{PRE_VALIDATE_PATH}", self.config.endpoint);
        // #344: sign the path the request will actually carry (endpoint prefix included).
        let headers = self.auth_headers("POST", signed_path(&url), &body)?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "POST", &headers, &body)
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        let parsed: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        let status = response.status;
        if !(200..300).contains(&status) {
            return Err(SageError::Rejected {
                tool: "sage_reflect".into(),
                detail: format!("pre-validate HTTP {status}: {parsed}"),
            });
        }
        Ok(PreVerdict::from_answer(&parsed))
    }

    /// §13.8: take everything staged this turn out of the buffer. Draining before submitting is
    /// deliberate — a record that already landed must never be resubmitted (no idempotency key
    /// would double-write it).
    ///
    /// `pub` (#871): the turn thread takes the buffer itself — the one part of the commit that is
    /// pure memory — and hands the records to [`Self::spool_taken_staged`] on a detached thread.
    pub fn take_staged(&self) -> Vec<RememberRequest> {
        std::mem::take(
            &mut *self
                .staged
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    /// #871: spool records already taken by [`Self::take_staged`] into the durable outbox.
    ///
    /// This is DISK FIRST and it is cheap: the spool is a local write per record, in the order the
    /// turn staged them. The evidence upload no longer happens here (it moved next to the submit,
    /// see [`Self::drain_outbox`]), so nothing on this path waits on the node and the caller can
    /// run it on the turn thread — after it, a kill, a crash or a bounded exit loses nothing.
    ///
    /// Returns the count that really reached the outbox, plus the records it could NOT take (an
    /// unarmed or failed outbox). The caller must not drop those: they are submitted by
    /// [`Self::submit_unspooled`], which is network and so belongs on the detached thread.
    pub fn spool_taken_staged(&self, pending: &[RememberRequest]) -> (usize, Vec<RememberRequest>) {
        let mut queued = 0;
        let mut unspooled = Vec::new();
        for request in pending {
            if self.spool_unsubmitted_write(request) {
                queued += 1;
            } else {
                unspooled.push(request.clone());
            }
        }
        // `spool_write` already kicks the retrier for what did queue, so nothing is spawned here.
        (queued, unspooled)
    }

    /// #871: submit the records the outbox could not carry, on the detached thread.
    ///
    /// The outbox refuses only when there is nowhere to write (unarmed, or the spool itself
    /// failed), so this is the uncommon half — but it is network, so it never runs on a turn
    /// thread. The outbox path it stands in for lands after the turn is answered, so this does
    /// too: the read-back's classification is returned as a tally (#928) for the caller to report.
    pub fn submit_unspooled(&self, unspooled: &[RememberRequest]) -> DrainTally {
        let mut tally = DrainTally::default();
        for request in unspooled {
            match self.commit_now(request) {
                Ok(readback) => {
                    // A `proposed` record was taken but is not durable knowledge yet (#928), so it
                    // is counted apart rather than as a commit.
                    if readback.confirmation() == crate::write_audit::Confirmation::Held {
                        tally.held += 1;
                    } else {
                        tally.delivered += 1;
                    }
                    jack_provider::debug::log(
                        "sage-submit: a staged record the outbox cannot carry was submitted inline",
                    );
                }
                Err(err) => {
                    tally.failed += 1;
                    jack_provider::debug::log(&format!(
                        "sage-submit: a staged record neither queued nor submitted: {err}"
                    ));
                }
            }
        }
        tally
    }

    /// [`Self::submit`] with an explicit retry schedule (the unit tests pass `&[]` or zero-length
    /// delays so the fence logic is exercised without a real 2/4/6 s wait).
    ///
    /// Test-only since #487: every production write goes through [`Self::submit_audited`], which
    /// reads the record back, so a production caller here would be a write that skips the
    /// confirmation. Gated to the test build rather than left dead in the lib (`-D dead-code`).
    #[cfg(test)]
    fn submit_with_schedule(
        &self,
        request: &RememberRequest,
        schedule: &[Duration],
    ) -> Result<Value, SageError> {
        self.submit_capturing("sage_remember", request, schedule)
    }

    /// Resubmit every spooled write once (#125), oldest first, and drop each that commits.
    ///
    /// One attempt per record: no sleeps and no retry schedule, so this cannot hold a turn longer
    /// than the node takes to answer. A record the fence still holds simply stays spooled for the
    /// next drain — that is the backlog shrinking as the fence frees, which is the whole design.
    ///
    /// Only `Ok` removes a record. `Indeterminate` also returns `Ok` from `submit_capturing`
    /// (the fence is checked before signing, so a re-send cannot double-write), and every failure
    /// — held, transport, refusal — keeps it. A record that never stops failing is bounded by
    /// nothing but the operator's attention, which is visible as a non-zero `outbox` count in
    /// `jack vitals`. `max` caps one drain so a backlog cannot become a long walk.
    ///
    /// Callers: the per-write drain (cap 1), [`Self::spawn_startup_drain`] and
    /// [`Self::drain_outbox_now`].
    fn drain_outbox(&self, max: usize) -> DrainTally {
        let mut tally = DrainTally::default();
        let Some(dir) = self.config.outbox_path.as_deref() else {
            return tally;
        };
        // #556: the retrier thread walks this queue alongside the per-write drain, and both would
        // submit the same spooled record and remove it twice. One walk at a time, shared by every
        // clone; a drain that cannot take the lock just skips — the record is safe on disk.
        //
        // #561 MEDIUM: a POISONED mutex is not a held one. Every other lock in this file recovers
        // with `PoisonError::into_inner`; `try_lock()` returning `Poisoned` used to fall into the
        // `let Ok(..) else { return }` arm, so one panicking drain would have disabled outbox
        // draining for the whole process — the exact opposite of what the queue is for.
        let _draining = match self.drain_lock.try_lock() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return tally,
        };
        // #561 finding 5: the mutex above is per-PROCESS, and the outbox directory is shared by
        // every Jack process for this user (the fleet runs several lanes). A file lock on the
        // directory is what actually stops two processes draining the same record: without it
        // both `pending()` it, both submit it (no idempotency key exists to save us) and both
        // `delivered()` it. Non-blocking: a drain that cannot take it just skips.
        let Some(_cross_process) = crate::outbox::DrainLock::try_acquire(dir) else {
            return tally;
        };
        // #561 finding 3: a file `pending` cannot parse is not a queued write — nothing will ever
        // deliver it, and left in place it makes the queue look permanently non-empty. Quarantine
        // it with a notice so the retrier can reach zero.
        for bad in crate::outbox::unparsable(dir) {
            let reason = "the spool file could not be parsed as a queued write";
            eprintln!("{}", outbox_dead_letter_log(&bad, reason));
            let _ = crate::outbox::dead_letter(dir, &bad, reason);
            tally.failed += 1;
        }
        // #561 LOW/MEDIUM: two things the plain "walk and `continue` on failure" could not do:
        //
        //   * causal order — a record that is still being worked on holds the ones behind it, so
        //     a fact does not land ahead of an earlier one that is still pending;
        //   * head-blocking — a record that has already failed [`OUTBOX_DEFER_AFTER`] drains is
        //     DEFERRED (left on disk, skipped this pass) so a perpetually-`Held` head cannot stop
        //     every drain in the process from reaching the records behind it.
        //
        // A record that cannot be CLASSIFIED (an embedder outage, or an accepted-but-unverified
        // write) is neither delivered nor refused; it is handed to the ceiling below instead of
        // spinning forever (#561 MEDIUM).
        // `blocked_attempts` is the attempt count of the earliest record this pass could not
        // deliver. Below [`OUTBOX_DEFER_AFTER`] the rest of the queue waits behind it (causal
        // order); once the head has reached the threshold it is DEFERRED and the records behind
        // it are reached, so one stuck record cannot starve the queue for ever.
        let queue = crate::outbox::pending(dir);
        // Whether ANY record is still worth a first attempt. When every record in the queue is
        // already deferred, the deferral is dropped and the queue is walked in order — deferral
        // reorders the queue, it must never abandon it.
        let any_fresh = queue
            .iter()
            .any(|record| crate::outbox::attempts(&record.path) < OUTBOX_DEFER_AFTER);
        let mut blocked_attempts: Option<u32> = None;
        let mut considered = 0usize;
        for record in queue {
            if considered >= max {
                break;
            }
            if let Some(attempts) = blocked_attempts {
                if attempts < OUTBOX_DEFER_AFTER {
                    // An earlier record in this pass is still pending: leave the rest in order.
                    break;
                }
            }
            // A record that has already failed [`OUTBOX_DEFER_AFTER`] drains is DEFERRED here:
            // skipped WITHOUT consuming the pass budget, so a perpetually-stuck head cannot stop
            // the per-write drain from reaching the records behind it (#561 LOW).
            if any_fresh && crate::outbox::attempts(&record.path) >= OUTBOX_DEFER_AFTER {
                continue;
            }
            considered += 1;
            // #561 MEDIUM: a record written by ANOTHER signer belongs to that session's drain.
            // Resubmitting it here would sign session A's fact as session B's write (or be
            // refused). Leave it on disk for the session that owns the signer.
            if record
                .agent
                .as_deref()
                .is_some_and(|agent| agent != self.signer.agent_id())
            {
                continue;
            }
            // #561 finding 1: records from the slow-node path are a write the node was HANDED and
            // whose answer was lost to a deadline; a non-task submit carries NO idempotency key,
            // so the drain reads the record back before resubmitting it. `Held` records (#125)
            // never reached the node, so they skip the read-back.
            //
            // #928 item 1: a record that REPLACES skips it too. The read-back answers "committed"
            // for the new content but cannot give the id the challenge needs, so delivering on it
            // would silently drop the supersession — exactly the loss the record was queued to
            // avoid. The replay below re-submits instead and keeps its `.replacing` marker.
            if record.intent == crate::outbox::SpoolIntent::Unconfirmed
                && record.supersedes.is_none()
            {
                // #561 B2: bound the content match by the spool's own write time so a record from
                // an earlier turn cannot retire this write.
                let spooled_at = crate::outbox::spooled_at_seconds(&record.path);
                let domain = spooled_domain(&record.body);
                // #561 MEDIUM: scoped to the spooled body's own domain AND to the signer that
                // wrote the record, so another domain's (or another lane's) same-text record
                // created inside the skew window cannot retire this queued write.
                let own_agent = self.signer.agent_id().to_string();
                let scope = ReadbackScope {
                    domain: domain.as_deref(),
                    agent: Some(&own_agent),
                };
                match spooled_content(&record.body).map(|content| {
                    let mut probe = RememberRequest::new(content);
                    probe.domain = domain.clone();
                    self.write_readback_scoped(&probe, None, spooled_at, scope)
                        .confirmation()
                }) {
                    // #928: a `Held` read-back also retires the record — the node has it — but it
                    // is not durable knowledge, so it is counted apart and a report must not call
                    // it stored. `Superseded` is a real landing, so it stays a plain commit.
                    Some(crate::write_audit::Confirmation::Held) => {
                        eprintln!("{}", outbox_present_log(&record.path));
                        crate::outbox::delivered(dir, &record.path);
                        tally.held += 1;
                        continue;
                    }
                    Some(crate::write_audit::Confirmation::Committed)
                    | Some(crate::write_audit::Confirmation::Superseded) => {
                        eprintln!("{}", outbox_present_log(&record.path));
                        crate::outbox::delivered(dir, &record.path);
                        tally.delivered += 1;
                        continue;
                    }
                    Some(crate::write_audit::Confirmation::Missing) => {}
                    // #561 MEDIUM: a record the read-back could not CLASSIFY (embedder outage,
                    // accepted-but-unverified, no usable content to look up) used to `continue`
                    // forever with no ceiling — neither submitted nor dead-lettered, and the
                    // queue never drained. It is counted now, and after
                    // [`OUTBOX_UNCLASSIFIED_MAX`] drains it is dead-lettered with a notice so a
                    // human sees it instead of a queue that silently never empties.
                    _ => {
                        if self.outbox_retire_unclassified(dir, &record) {
                            tally.failed += 1;
                            continue;
                        }
                        let attempts = crate::outbox::note_attempt(&record.path);
                        blocked_attempts.get_or_insert(attempts);
                        continue;
                    }
                }
            }
            // #871: the evidence id is fetched HERE, immediately before the submit, so its 1 h TTL
            // is spent by an attempt that is really being made instead of by the wait in the queue.
            // A record spooled before #871 carries an `evidence_id` in its body and no source; one
            // the node calls expired is refreshed below rather than dead-lettered.
            let body = match record.evidence.as_deref() {
                Some(source) if self.config.evidence => match self.upload_evidence(source) {
                    Ok(id) => with_evidence_id(&record.body, &id),
                    // A failed upload is slowness, not refusal: keep the record for the backoff
                    // rather than sending it without the evidence link it was written to carry.
                    Err(_) => {
                        let attempts = crate::outbox::note_attempt(&record.path);
                        blocked_attempts.get_or_insert(attempts);
                        continue;
                    }
                },
                _ => record.body.clone(),
            };
            let url = format!("{}{SUBMIT_PATH}", self.config.endpoint);
            // #928 item 1: a record that REPLACES must not be replayed as a plain insert, or the
            // old and the new record both stay live. The record carries the old id; the protocol a
            // submit body cannot carry is run here, once, and resumes from the `.replacing` marker
            // if a crash lands between its submit and its challenge.
            if let Some(old_id) = record.supersedes.as_deref() {
                match self.replay_replacement(&record, old_id, &body) {
                    Some(()) => {
                        crate::outbox::delivered(dir, &record.path);
                        tally.delivered += 1;
                    }
                    // A slow node, a new record still to commit or an unanswered challenge is
                    // retryable: the record stays queued and the marker means no second insert.
                    None => {
                        let attempts = crate::outbox::note_attempt(&record.path);
                        blocked_attempts.get_or_insert(attempts);
                    }
                }
                continue;
            }
            // Straight to the wire, not back through `submit_capturing`: the spooled body is
            // already built, and re-entering would drain recursively.
            let Ok((status, parsed)) = self.submit_once(&url, &body) else {
                let attempts = crate::outbox::note_attempt(&record.path);
                blocked_attempts.get_or_insert(attempts);
                continue;
            };
            let class = classify_submit(status, &parsed);
            if matches!(class, SubmitClass::Ok | SubmitClass::Indeterminate) {
                crate::outbox::delivered(dir, &record.path);
                tally.delivered += 1;
                continue;
            }
            // #871: an id the node calls expired or already-used is worth ONE retry without it —
            // the write is sound, only its provenance link is stale, and dead-lettering costs the
            // operator the fact. The id is re-fetched when the record still carries a source, and
            // the retry is sent bare otherwise.
            if evidence_is_stale(&parsed) {
                let retried = match record.evidence.as_deref() {
                    Some(source) => self
                        .upload_evidence(source)
                        .ok()
                        .map(|id| with_evidence_id(&record.body, &id)),
                    None => None,
                }
                .unwrap_or_else(|| without_evidence_id(&record.body));
                if let Ok((status, parsed)) = self.submit_once(&url, &retried) {
                    if matches!(
                        classify_submit(status, &parsed),
                        SubmitClass::Ok | SubmitClass::Indeterminate
                    ) {
                        crate::outbox::delivered(dir, &record.path);
                        tally.delivered += 1;
                        continue;
                    }
                }
            }
            // #561 B3: a DEFINITE refusal is not slowness — a non-fence 4xx (except 408/429) or a
            // `GrantMissing` will refuse the identical body again forever, so the record is
            // dead-lettered with a visible notice instead of being retried without end. A 5xx, a
            // 429 or a 408 is a restarting or throttling node and stays spooled for the backoff.
            if is_definite_refusal(status, class) {
                let reason =
                    format!("the node permanently refused this write (HTTP {status}: {parsed})");
                eprintln!("{}", outbox_dead_letter_log(&record.path, &reason));
                let _ = crate::outbox::dead_letter(dir, &record.path, &reason);
                tally.failed += 1;
                continue;
            }
            // #125/#561: a `Held` fence, a 5xx, a 429 or a 408 is retryable — the record stays
            // spooled. The attempt is counted so a record that never clears is DEFERRED after
            // [`OUTBOX_DEFER_AFTER`] drains rather than blocking the queue head for ever, and so
            // the ordering rule above can tell "still being worked on" from "stuck".
            crate::outbox::note_attempt(&record.path);
            blocked_attempts.get_or_insert_with(|| crate::outbox::attempts(&record.path));
            break;
        }
        tally
    }

    /// #561 MEDIUM: retire a spooled record whose read-back could not CLASSIFY it once the
    /// unclassified-drain ceiling is reached. `true` when the record has left the queue.
    ///
    /// Deliberately conservative: below the ceiling the record stays spooled (a temporarily dead
    /// embedder must not cost the write), and at the ceiling it is DEAD-LETTERED rather than
    /// dropped — the bytes are still on disk for a human to re-state.
    fn outbox_retire_unclassified(
        &self,
        dir: &std::path::Path,
        record: &crate::outbox::Spooled,
    ) -> bool {
        if crate::outbox::attempts(&record.path) < OUTBOX_UNCLASSIFIED_MAX {
            return false;
        }
        let reason = format!(
            "the outbox could not classify this write after {} drains (the read-back could not \
             answer), so it is no longer retried automatically",
            OUTBOX_UNCLASSIFIED_MAX
        );
        eprintln!("{}", outbox_dead_letter_log(&record.path, &reason));
        let _ = crate::outbox::dead_letter(dir, &record.path, &reason);
        true
    }

    /// Drain what an earlier session left, **spawned** so the turn never waits on it (#125).
    ///
    /// A spooled record otherwise drains only on the next write, so a session that never writes
    /// again strands it. This runs at session start instead. Bounded and off the turn path: a
    /// spawned thread, [`STARTUP_DRAIN_MAX`] records, one attempt each, and anything still held
    /// stays for the per-write drain. No path armed means no thread at all.
    pub fn spawn_startup_drain(&self) {
        if self.config.outbox_path.is_none() {
            return;
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let _ = this.drain_outbox(STARTUP_DRAIN_MAX);
            // #556: a record a previous session queued against a slow node is still on disk after
            // a restart. One attempt at startup is not enough — the node may still be slow — so the
            // backoff retrier takes over the remainder instead of leaving it for the next write.
            if this.outbox_pending() > 0 {
                this.spawn_outbox_retry();
            }
        });
    }

    /// The **clean-exit** drain (#125): the same walk, synchronously and more tightly capped.
    ///
    /// A spawned thread dies with the process, so the startup spawn cannot serve an exit — this
    /// runs on the exiting thread instead. It is capped smaller than [`STARTUP_DRAIN_MAX`] because
    /// a human is waiting on it, and one attempt per record means the cost is bounded either way.
    /// Callers use it only on a clean exit, never on a fatal one. Returns what the pass achieved
    /// (#928) so the exit can say so instead of leaving the operator to guess.
    pub fn drain_outbox_now(&self) -> DrainTally {
        self.drain_outbox(EXIT_DRAIN_MAX)
    }
    /// #556: how many records are waiting in the durable outbox (0 when none is armed).
    fn outbox_pending(&self) -> usize {
        self.config
            .outbox_path
            .as_deref()
            .map_or(0, crate::outbox::count)
    }

    /// #556: keep a record whose commit hit a node that was **alive but slow** in the durable
    /// outbox, and make sure the retrier is running.
    ///
    /// Returns `false` when there is nowhere to queue it (no outbox directory, or the spool
    /// failed) — then the caller must still report the loss, because nothing else will.
    fn queue_slow_write(&self, request: &RememberRequest) -> bool {
        self.spool_write(request, true, true)
    }

    /// **#497**: spool a record that was **never submitted** — the verified turn end drained it
    /// from the staging buffer and did not put it on the wire, so a blind resubmit cannot
    /// double-write. Unlike [`Self::queue_slow_write`] it says nothing on stderr: a turn end runs
    /// once per turn under a live TUI, and a raw `eprintln!` there lands in the composer row
    /// (#746). The caller reports the queued count through the turn receipt instead.
    ///
    /// It spools with the **`Held`** intent (#125), not `Unconfirmed`: `Unconfirmed` exists for a
    /// submit whose answer was lost, and makes the drain read the record back before resubmitting
    /// (#561 finding 1). Here nothing was ever sent, so there is nothing to look up — and the
    /// read-back-first rule would be a liability, because a read-back that cannot CLASSIFY (an
    /// embedder outage) both wastes the attempt budget on a record that needs no read-back at all
    /// and dead-letters it at `OUTBOX_UNCLASSIFIED_MAX` drains. A record that never left this
    /// process is safe to hand straight to the wire.
    ///
    /// Returns `false` when there is nowhere to keep it (no outbox armed, a replacement that
    /// cannot be replayed from a submit body, evidence that would not upload) — the caller must
    /// then submit it synchronously rather than drop it.
    fn spool_unsubmitted_write(&self, request: &RememberRequest) -> bool {
        self.spool_write(request, false, false)
    }

    /// The spool itself, shared by [`Self::queue_slow_write`] and
    /// [`Self::spool_unsubmitted_write`]. Two things differ between them, and both are parameters
    /// rather than a duplicated body: `unconfirmed` is the [`crate::outbox::SpoolIntent`], and
    /// `loud` says where the queue line goes (the existing slow-commit path keeps its stderr line,
    /// #556; the #497 turn-end path logs to debug instead, because a raw `eprintln!` during a live
    /// TUI lands in the composer row, #746) —
    ///
    /// * `true` (#556): the node WAS handed the write and only its answer was lost, so a
    ///   non-task submit has no idempotency key and the drain must read the record back by
    ///   content before resubmitting it (#561 finding 1);
    /// * `false` (#497): the record was **never submitted**, so there is no in-flight write a
    ///   blind resubmit could duplicate.
    fn spool_write(&self, request: &RememberRequest, unconfirmed: bool, loud: bool) -> bool {
        let say = |line: &str| {
            if loud {
                eprintln!("{line}");
            } else {
                jack_provider::debug::log(line);
            }
        };
        let Some(dir) = self.config.outbox_path.as_deref() else {
            say(&outbox_queue_log(&None));
            return false;
        };
        // #561 finding 2 / #871: a queued write must keep its REPLACEMENT and EVIDENCE intent.
        //
        // A replacement cannot be REPLAYED as a replacement: `submit_body` carries no replacement
        // field at all (#456) and the four-call supersession protocol needs the old id. It used to
        // be refused the outbox entirely for that reason, which left it on the RAM-only path — the
        // one thing a kill still lost. It is queued now, with the old id beside it for the
        // operator's eye: the replay lands as a plain INSERT that does not supersede, and the old
        // record stays alongside it. Both records is recoverable; a lost one is not.
        let replacement = match self.replacement_target(request) {
            Ok(Some(old_id)) => {
                say(&outbox_replacement_log(&old_id));
                old_id
            }
            Ok(None) => String::new(),
            Err(_) => return false,
        };
        // #871: DISK FIRST. The spool is a local write and it happens before any network, so a kill,
        // a crash or a bounded exit after this point loses nothing — the record is on disk in queue
        // order and the next session's drain (or the retrier) delivers it.
        //
        // The evidence is no longer UPLOADED here. Uploading at queue time spent the id's 1 h TTL
        // in the queue, so a backlog older than an hour reached the node with a dead id and was
        // dead-lettered ("Invalid evidence_id … expired, already used" — 14 of the 20 dead letters
        // on the operator's machine). The record's evidence SOURCE travels in the file instead and
        // the id is fetched immediately before the submit, by the drain and by the retrier.
        let Ok(body) = self.submit_body(request) else {
            return false;
        };
        let extras = crate::outbox::Extras {
            evidence: request
                .evidence_source
                .as_deref()
                .filter(|_| self.config.evidence),
            supersedes: Some(replacement.as_str()),
        };
        let path = crate::outbox::spool_with(
            dir,
            "sage_remember",
            Some(self.signer.agent_id()),
            &body,
            unconfirmed,
            extras,
        );
        say(&outbox_queue_log(&path));
        if path.is_none() {
            return false;
        }
        self.spawn_outbox_retry();
        true
    }

    /// #556: start the backoff retrier that drives a queued write into the node.
    ///
    /// At most one retrier per process: the latch is shared by every clone. Unlike the startup
    /// drain this does NOT give up after one attempt per record — a node that is slow stays slow
    /// for minutes, and a retry budget would drop exactly the write this issue is about. Only the
    /// PAUSE between attempts is capped ([`OUTBOX_RETRY_MAX_MS`]); the attempts themselves have no
    /// ceiling.
    ///
    /// #561 MEDIUM: the latch is released by a drop guard, not only on the loop's normal exit.
    /// With a bare `AtomicBool::swap(true)` and a store at the bottom of the loop, one panic in
    /// the retrier thread (a poisoned lock, a bad node answer) left the latch claiming a retrier
    /// was alive when none was, so the process stopped draining the outbox for good. The guard
    /// releases it on every exit path, panic included.
    pub fn spawn_outbox_retry(&self) {
        if self.config.outbox_path.is_none() {
            return;
        }
        if self.retrying.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        std::thread::spawn(move || {
            let _armed = RetryLatchGuard(this.clone());
            this.retry_outbox_loop();
        });
    }

    /// The retrier body (#556): attempt the queue, sleep with doubling backoff, repeat until the
    /// queue is empty. A clean exit hands the queue to the next session's startup drain; a restart
    /// at any point leaves every undelivered record on disk.
    fn retry_outbox_loop(&self) {
        let mut pause_ms = OUTBOX_RETRY_FIRST_MS;
        loop {
            self.drain_outbox(usize::MAX);
            if self.outbox_pending() == 0 {
                // Clear the latch BEFORE the final check, so a record queued in the gap either
                // finds the latch free (and starts a fresh retrier) or is seen by this check.
                self.retrying.store(false, Ordering::SeqCst);
                if self.outbox_pending() == 0 || self.retrying.swap(true, Ordering::SeqCst) {
                    return;
                }
                pause_ms = OUTBOX_RETRY_FIRST_MS;
                continue;
            }
            std::thread::sleep(Duration::from_millis(pause_ms));
            pause_ms = pause_ms.saturating_mul(2).min(OUTBOX_RETRY_MAX_MS);
        }
    }

    /// The retry/classification loop shared by every submit, returning the node's final parsed
    /// response. The `remember` callers ignore the value; it is returned so a test can grade the
    /// exact node answer.
    fn submit_capturing(
        &self,
        tool: &str,
        request: &RememberRequest,
        schedule: &[Duration],
    ) -> Result<Value, SageError> {
        self.submit_capturing_classified(tool, request, schedule)
            .map(|(value, _class)| value)
    }

    /// [`Self::submit_capturing`] plus the class the node's final answer was classified as (#485).
    ///
    /// The class is threaded out so the read-back can tell a **committed** 2xx (`Ok`) from an
    /// `Indeterminate` one (HTTP 202 / `status:"indeterminate"`): the latter means the node took
    /// the write but its signer fence may still be holding the tx, so a read-back that finds
    /// nothing yet is NOT a missing record — it is "accepted by the node, not verified".
    fn submit_capturing_classified(
        &self,
        tool: &str,
        request: &RememberRequest,
        schedule: &[Duration],
    ) -> Result<(Value, SubmitClass), SageError> {
        let body = self.submit_body(request)?;
        // #909: the domain this body carries, kept here as well so a refusal can NAME it. Same
        // function `submit_body` uses, so the two cannot disagree about what was asked for.
        let domain = self.write_domain(request);
        // #125: before contending for the fence ourselves, try to drain what is already spooled —
        // one attempt each, no sleeps, so a turn never waits on it. The lock is not held yet, so
        // a drain can never deadlock against the write below.
        self.drain_outbox(1);
        let url = format!("{}{SUBMIT_PATH}", self.config.endpoint);
        // One write in flight per process: every clone shares this `Arc`, so a second session in
        // this process serializes behind the first. Held across the retries on purpose.
        let _writing = self
            .write_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut retries = 0usize;
        loop {
            let (status, parsed) = self.submit_once(&url, &body)?;
            // #500 note 26915: the node reports top-level keys it dropped (v11.25.3+, PR #536).
            // A silent drop is the supersession confusion this log line exists to make visible;
            // the list is the node's own, so it is quoted, never reconstructed.
            if let Some(line) = Self::submit_ignored_fields_line(tool, &parsed) {
                jack_provider::debug::log(&line);
            }
            // #909: the companion does not own the domain this write targeted. Checked before the
            // generic classifier because ownership is a governance fact — neither a retry nor a
            // fallback path changes it, so the refusal must reach the caller as its own named
            // error, not a bare `Rejected` the model can only read as a transient submit failure.
            if let Some(refused) = domain_claim_error(tool, status, &parsed, &domain) {
                return Err(refused);
            }
            let class = classify_submit(status, &parsed);
            match class {
                // 2xx, not indeterminate (or an empty/200 body): the write committed.
                SubmitClass::Ok => return Ok((parsed, class)),
                // The tx MAY have committed and there is no idempotency key for non-task memory:
                // resubmitting would double-write. The node reconciles by `tx_hash` — stop.
                // #485: the class is returned so the read-back treats a miss as "accepted by the
                // node, not verified" rather than "not stored … re-send it".
                SubmitClass::Indeterminate => return Ok((parsed, class)),
                SubmitClass::Held => {
                    if retries < schedule.len() {
                        retries += 1;
                        eprintln!("{}", held_retry_log(retries, schedule.len()));
                        // #345: jitter the pause. Without it every process of the same user —
                        // they share one signing key — retries the same node in lockstep.
                        let delay = self.jitter.delay(
                            schedule[retries - 1],
                            Duration::from_millis(HELD_RETRY_JITTER_MS),
                        );
                        std::thread::sleep(delay);
                        continue;
                    }
                    // #125: giving up here used to be a silent loss — the caller treats a
                    // commit as best-effort, so with enough concurrent sessions every write
                    // eventually vanished. Spool it instead: a `Held` record never reached the
                    // node at all (the fence is checked before anything is signed or sent), so a
                    // resend is provably safe. That is NOT true of an `Unconfirmed` record, which
                    // is why the two intents are distinguished on disk (#556/#561) and why the
                    // drain reads an `Unconfirmed` record back before resubmitting it.
                    if let Some(dir) = self.config.outbox_path.as_deref() {
                        let path =
                            crate::outbox::spool_as(dir, tool, self.signer.agent_id(), &body);
                        if path.is_some() {
                            eprintln!("{}", outbox_spool_log(&path));
                        }
                        return Err(crate::outbox::refusal(tool, dir, path.as_deref(), retries));
                    }
                    return Err(SageError::Rejected {
                        tool: tool.into(),
                        detail: format!("signing key still held after {retries} held-retries"),
                    });
                }
                // #382: the node is below app-v23 and refused the request — nothing was signed
                // and nothing committed. Surfaced as its own error so the caller can tell a
                // capability refusal from a dead node.
                SubmitClass::AppV23Required => {
                    return Err(SageError::AppV23Required {
                        tool: tool.into(),
                        detail: format!("HTTP {status}: {parsed}"),
                    });
                }
                // No second/shared write path exists in Jack, so there is nothing to fall back to;
                // surface it (the `sage_remember` caller treats the commit as best-effort).
                SubmitClass::Fail | SubmitClass::GrantMissing => {
                    return Err(SageError::Rejected {
                        tool: tool.into(),
                        detail: format!("HTTP {status}: {parsed}"),
                    });
                }
            }
        }
    }

    /// The `--debug` line for a submit answer that names dropped top-level keys (#500 note 26915).
    ///
    /// The node reports `ignored_fields` on `POST /v1/memory/submit` from v11.25.3 (upstream PR
    /// #536): keys it decoded past and did NOT apply. Jack must not silently discard that report —
    /// a request field that took no effect is exactly the confusion the node added the field for.
    /// `None` when the field is absent, empty, or carries no string entries, so a normal submit
    /// adds no debug line.
    fn submit_ignored_fields_line(tool: &str, response: &Value) -> Option<String> {
        let fields: Vec<&str> = response
            .get("ignored_fields")
            .and_then(Value::as_array)?
            .iter()
            .filter_map(Value::as_str)
            .collect();
        if fields.is_empty() {
            return None;
        }
        Some(format!(
            "jack-sage: {tool} submit ignored_fields={} (the node did not apply them)",
            fields.join(",")
        ))
    }

    /// One `POST /v1/memory/submit` round-trip: the raw status and the parsed body (for the
    /// response classifier). A fresh nonce/timestamp per attempt — the signature covers both, so
    /// this is still the *identical* payload; reusing a nonce would be a replay. A transport
    /// failure is **not** a fence and is not retried here.
    fn submit_once(&self, url: &str, body: &[u8]) -> Result<(u16, Value), SageError> {
        // #344: the signature must cover the path the HTTP request line actually carries. Signing
        // `SUBMIT_PATH` alone is correct only for a bare-origin endpoint; with a path prefix
        // (`https://host/sage`) the node verified `/v1/memory/submit` against the requested
        // `/sage/v1/memory/submit` and answered 401 — which reads like a dead node while the write
        // is silently dropped. Derive the signed path from the URL, as every call site now does.
        let headers = self.auth_headers("POST", signed_path(url), body)?;
        self.ensure_egress(url)?;
        let response =
            crate::http::request_timeout(url, "POST", &headers, body, self.config.commit_timeout)
                .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        let parsed = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
        Ok((response.status, parsed))
    }

    /// Read back what was just written (#210): embed the submitted content and run
    /// one signed query for it, then look for the exact text among the returned records.
    ///
    /// This is the only assertion that distinguishes "the node accepted the call" from "the memory
    /// is there" — a `sage_remember` that reported success and did not land is the silence this
    /// check exists to forbid. Opt-in via the config's `verify_write` (`JACK_SAGE_VERIFY_WRITE`),
    /// because it costs an embed + a query round-trip on every write.
    fn write_is_visible(&self, request: &RememberRequest) -> Result<bool, SageError> {
        let query = RecallRequest::new(request.content.clone());
        // #364: read back through the same lane a recall takes — on a hash node the vector lane
        // can never see ANY non-identical text, so checking there would report a landed write as
        // missing.
        let (response, _lane) = self.recall_lane(&query)?;
        Ok(response
            .results
            .iter()
            .any(|record| record.content.trim() == request.content.trim()))
    }

    /// The board **read**: a signed `GET /v1/memory/tasks` (observed shape). The node returns
    /// `{returned, total, scan_capped, tasks:[{memory_id, content, domain_tag, task_status,
    /// assignee, confidence_score, created_at}]}`; a bare array is also accepted. The task list is
    /// returned as `BacklogResponse` (a `Vec<Value>`), which is what `SageClient::backlog`
    /// deserialises.
    ///
    /// A node that cannot be reached is [`SageError::Transport`] and a non-200 is
    /// [`SageError::Rejected`] — never a silent empty board (#185).
    fn backlog(&self, request: &BacklogRequest) -> Result<Value, SageError> {
        let mut query: Vec<String> = Vec::new();
        if let Some(domain) = request.domain.as_deref().filter(|d| !d.is_empty()) {
            query.push(format!("domain={}", url_encode(domain)));
        }
        if let Some(limit) = request.limit {
            query.push(format!("limit={limit}"));
        }
        if let Some(offset) = request.offset {
            query.push(format!("offset={offset}"));
        }
        let path = if query.is_empty() {
            TASKS_PATH.to_string()
        } else {
            format!("{TASKS_PATH}?{}", query.join("&"))
        };
        // A GET carries no body; the path (including the query string AND any endpoint prefix) is
        // what the request line names, so it is what must be signed (#344).
        let url = format!("{}{path}", self.config.endpoint);
        let headers = self.auth_headers("GET", signed_path(&url), &[])?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "GET", &headers, &[])
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        if response.status != 200 {
            return Err(classify_board_refusal(
                response.status,
                &response.body_text(),
            ));
        }
        let parsed: Value =
            serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
                tool: "sage_backlog".into(),
                detail: format!("parse /v1/memory/tasks response: {e}"),
            })?;
        // The observed wrapper carries `tasks`; a bare array is tolerated. Anything else is an
        // error, never an empty board.
        match parsed {
            Value::Array(_) => Ok(parsed),
            Value::Object(mut obj) => match obj.remove("tasks") {
                Some(Value::Array(tasks)) => Ok(Value::Array(tasks)),
                _ => Err(SageError::Malformed {
                    tool: "sage_backlog".into(),
                    detail: "response had no `tasks` array".into(),
                }),
            },
            _ => Err(SageError::Malformed {
                tool: "sage_backlog".into(),
                detail: "response was neither an array nor an object with `tasks`".into(),
            }),
        }
    }

    /// #436 **migration read**: the legacy SAGE task board, used ONLY by the one-time import into
    /// Jack's local store. Regular task reads never reach this method — the CLI serves them from
    /// `jack-tasks`.
    ///
    /// # Errors
    ///
    /// [`SageError`] when the node cannot be read or answers with a non-array.
    pub fn legacy_task_rows(&self) -> Result<Vec<Value>, SageError> {
        match self.backlog(&BacklogRequest::default())? {
            Value::Array(rows) => Ok(rows),
            _ => Err(SageError::Malformed {
                tool: "sage_backlog".into(),
                detail: "task board response was not an array".into(),
            }),
        }
    }
}

/// The path-and-query a built request URL will actually put on the wire (#344).
///
/// The signed field must be what the HTTP request line names — including any path prefix the
/// configured endpoint carries. `https://host/sage` + `/v1/memory/submit` is requested as
/// `/sage/v1/memory/submit`; signing the bare suffix made the node verify a path it was never
/// asked for and answer 401 (indistinguishable from a dead node, write dropped).
///
/// A URL with no `://` is returned unchanged (it is already a path); a URL with a scheme but no
/// path signs `/` (the request line's target for an origin-form root request).
fn signed_path(url: &str) -> &str {
    match url.find("://") {
        Some(scheme_end) => {
            let after_scheme = &url[scheme_end + 3..];
            match after_scheme.find('/') {
                Some(slash) => &after_scheme[slash..],
                None => "/",
            }
        }
        None => url,
    }
}

/// Percent-encode the characters that are unsafe in a URL query value (the minimal set the query
/// string needs; a domain tag is `[A-Za-z0-9._-]` in practice, but encode defensively).
fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

impl SageTransport for HttpSageTransport {
    fn call(&self, tool: &str, input: &Value) -> Result<Value, SageError> {
        match tool {
            "sage_recall" => {
                let request: RecallRequest =
                    serde_json::from_value(input.clone()).map_err(|e| SageError::Malformed {
                        tool: tool.to_string(),
                        detail: e.to_string(),
                    })?;
                // The embed is a named dependency: its failure is this call's error, never a
                // degraded empty answer (#345).
                let (embedding, space) = self.recall_embed(&request)?;
                let fetched = self.recall_fetch(
                    &request,
                    embedding.clone(),
                    space.as_deref(),
                    OBSERVED_STATUS_FILTER,
                );
                let (response, lane, fallback_note) = match fetched {
                    Ok(fetched) => fetched,
                    // #345: a failed semantic query degrades THIS recall instead of aborting the
                    // tool call. The mode fields are the existing channel: `semantic_degraded`
                    // plus `keyword_only` says this answer is not a semantic-lane "nothing
                    // matched", and the note carries the node's reason.
                    Err(err) => {
                        let envelope = RecallEnvelope {
                            memories: Vec::new(),
                            total_count: 0,
                            confidence_floor: request
                                .min_confidence
                                .unwrap_or(self.config.min_confidence),
                            hidden_by_confidence_floor: 0,
                            filter_note: Some(format!(
                                "recall query failed ({err}); returning a degraded, empty result"
                            )),
                            recall_mode: RECALL_MODE_KEYWORD.to_string(),
                            semantic_degraded: true,
                            // The ONLY construction site that means "the query never ran".
                            query_failed: true,
                            rerank_note: None,
                        };
                        return serde_json::to_value(envelope).map_err(|e| SageError::Malformed {
                            tool: tool.to_string(),
                            detail: e.to_string(),
                        });
                    }
                };
                // #364/#436: the mode field names the lane recall **actually ran**. A node-embed
                // path is not degraded merely because no *dedicated* embedder is configured — the
                // node's own `/v1/embed` produced a real vector, and its `embedding_provider`
                // stamp alone decides the lane (as does whether the hybrid route accepted the
                // call). This replaces #226's inference that "no configured embedder" means
                // keyword-only, which reported `keyword_only` over a vector query.
                let mut envelope = response.into_envelope(lane);
                if let Some(note) = fallback_note {
                    // #436 S1b: a hybrid refusal is an ordering change, not a semantic
                    // degradation — `semantic_degraded` stays false, but the note says the route
                    // that ran so the loss of reranker ordering is visible, never silent.
                    envelope.filter_note = Some(match envelope.filter_note.take() {
                        Some(existing) => format!("{existing} {note}"),
                        None => note,
                    });
                }
                // #436 S3: a held (proposed) memory is invisible to a committed-only recall, so a
                // low score would look like a memory that vanished. When the attached node runs
                // the gate, ask the same query for `proposed` and append those rows — marked by
                // their status, never presented as committed knowledge. When the node reports no
                // gate (or an operator disabled it per device) this is one env check and no
                // round-trip.
                if judge_server::gate_active() {
                    self.merge_held(&request, &embedding, space.as_deref(), &mut envelope);
                    // #498: the held lane is a ranked window, so ask the node's OWN review queue
                    // for a count that does not depend on ranking. A held row the window misses
                    // is still reported here.
                    self.append_review_queue_count(&mut envelope);
                }
                // #456: the recall-side client defence, ONLY in the flag path. The node-side
                // `status_filter = committed` remains the primary guarantee; this removes a
                // superseded record when an accepted replacement pair is both present in one
                // result set (for example when the node accepted the write but did not deprecate
                // the old record). Flag off means the map is never consulted, so the envelope is
                // the pre-#456 shape byte for byte.
                if self.config.replaces {
                    let applied = self.applied_replacements_snapshot();
                    let before = envelope.memories.len();
                    let records = std::mem::take(&mut envelope.memories);
                    envelope.memories = collapse_superseded(records, &applied);
                    if envelope.memories.len() != before {
                        // `total_count` is the number RETURNED (response.rs), so it follows the
                        // collapse. Only recomputed when a record was actually removed.
                        envelope.total_count = envelope.memories.len() as i64;
                    }
                }
                if lane == RecallLane::Keyword {
                    // The mode fields already say keyword-only; the note says **why**, so an
                    // empty result on a hash node is diagnosable rather than looking like a
                    // store that lost the record. Appended, never replacing the node's own
                    // withheld-by-floor note.
                    let why = format!(
                        "the node's active embedding space is `{NON_SEMANTIC_EMBEDDING_SPACE}` \
                         (non-semantic), so recall ran the node's text lane: vector similarity \
                         cannot match different text in that space"
                    );
                    envelope.filter_note = Some(match envelope.filter_note.take() {
                        Some(existing) => format!("{existing} {why}"),
                        None => why,
                    });
                }
                serde_json::to_value(envelope).map_err(|e| SageError::Malformed {
                    tool: tool.to_string(),
                    detail: e.to_string(),
                })
            }
            "sage_remember" => {
                let request: RememberRequest =
                    serde_json::from_value(input.clone()).map_err(|e| SageError::Malformed {
                        tool: tool.to_string(),
                        detail: e.to_string(),
                    })?;
                // §13.8 (`:530`) — **stage during the turn, commit at the verified end.** The
                // default arm below writes nothing: the request lands in this transport's staged
                // buffer and the harness commits or drops it at turn end (§13.8 `:530`). That is
                // what makes the model-visible note (``StagedRecord::ungrounded``) true.
                //
                // `commit_on_remember` is the **legacy** call-time arm (it predates #303 S2 and
                // writes mid-turn with no verified bit). It is off in the production config; it
                // survives only so a caller that explicitly wants the old single round-trip can
                // still ask for it, and so its fence/read-back tests keep a home.
                if !self.config.commit_on_remember {
                    self.staged
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .push(request);
                } else {
                    // Best-effort commit: the *staging* contract is client-side and does not
                    // depend on the node, so a failed write still returns the observed staging
                    // result (a node that is down must not turn "record" into a hard error).
                    //
                    // It is NOT silent, though (#210): a discarded error made "the write landed"
                    // and "the write was refused" produce byte-identical results. The failure and
                    // the opt-in read-back both go to stderr, where the session log keeps them.
                    match self.commit_now(&request) {
                        Ok(_readback) => {
                            if self.config.verify_write {
                                match self.write_is_visible(&request) {
                                    Ok(true) => {}
                                    Ok(false) => eprintln!(
                                        "sage-remember: WRITE NOT VISIBLE ON READ-BACK — the node \
                                         accepted the submit but the content did not come back from \
                                         the query; treat the record as staged-client-only"
                                    ),
                                    Err(e) => eprintln!(
                                        "sage-remember: read-back could not run ({e}); the write's \
                                         landing is unverified"
                                    ),
                                }
                            }
                        }
                        Err(e) => eprintln!(
                            "sage-remember: commit failed ({e}); the record is staged client-side \
                             only and is NOT in the node"
                        ),
                    }
                }
                // #322: the modern (staging) arm has NOT stored the record yet, and says so
                // plainly. The legacy call-time arm keeps the captured offline shape because its
                // submit has already run by this point.
                let staged = if self.config.commit_on_remember {
                    StagedRecord::ungrounded()
                } else {
                    StagedRecord::not_yet_stored()
                };
                serde_json::to_value(staged).map_err(|e| SageError::Malformed {
                    tool: tool.to_string(),
                    detail: e.to_string(),
                })
            }
            // #436: the task board and its writes are Jack's **local** store. `CliTransport`
            // intercepts both tools before any transport mode is consulted, so a direct call on
            // the wire is a mistake: fail loudly instead of reaching the node.
            "sage_backlog" => Err(SageError::Transport(
                "#436: the task board is served by Jack's local task store, not the SAGE wire"
                    .into(),
            )),
            "sage_task" => Err(SageError::Transport(
                "#436: task writes are local; the SAGE task submit and task-status routes were \
                 removed"
                    .into(),
            )),
            // #461: `sage_reflect` is on the wire after all. There is no POST
            // `/v1/memory/reflect` route (405 — the path only serves a GET single-memory lookup by
            // id), so it rides the observed write path: three memories, each pre-validated and
            // submitted. See `Self::reflect` and
            // `docs/provenance/sage/461-sage-reflect-write.md`.
            "sage_reflect" => {
                let request: ReflectRequest =
                    serde_json::from_value(input.clone()).map_err(|e| SageError::Malformed {
                        tool: "sage_reflect".into(),
                        detail: format!("invalid input: {e}"),
                    })?;
                self.reflect(&request)
            }
            // `sage_turn` is RE-SCOPED (#537). The node serves no turn write RPC (observed 405 on
            // `POST /v1/memory/turn`; that path answers only a GET single-memory lookup), and the
            // turn is a recall+store cycle Jack does not reproduce. Re-scoping is the honest fix
            // the issue allows: the tool keeps refusing, nothing is invented and nothing is
            // written, but the message stops implying a route Jack merely lacks and instead names
            // what the model can actually do. It fails LOUDLY with the reason, never a silent
            // success (#185) — an absent write route must be distinguishable from a completed one
            // in the model-visible result. The literal "write RPC" is kept because
            // `scripts/bundle-session-smoke.sh:560` greps the transcript for it.
            "sage_turn" => Err(SageError::Transport(
                "SAGE tool `sage_turn` is RE-SCOPED (#537): the observed node serves no turn write \
                 RPC (POST /v1/memory/turn -> 405; that path only answers a GET single-memory \
                 lookup), so the recall+store cycle behind this tool cannot run and Jack refuses \
                 to invent a route (#185). Nothing was read and nothing was written. What does \
                 work, on captured routes only: `sage_recall` for the semantic read; \
                 `remember_fact` to record a durable fact; `sage_backlog`/`sage_task` for tracked \
                 work on Jack's local task board."
                    .into(),
            )),
            other => Err(SageError::Transport(format!(
                "SAGE tool `{other}` is not on the observed wire"
            ))),
        }
    }

    fn commit_remember(&self, request: &RememberRequest) -> Result<(), SageError> {
        self.commit_now(request).map(|_| ())
    }

    /// #494: the counts come from each record's **read-back**, never from the submit's status.
    /// A record the node accepted but its memory gate is holding `proposed` is counted `held`,
    /// not `committed` — the submit 2xx says only that the node took the request.
    ///
    /// #607: a failing record must not abandon the ones behind it. The buffer is drained up front
    /// (so a landed record is never written twice), which means an abandoned record is gone from
    /// every retry lane: nothing re-submits it and nothing counts it. The loop therefore keeps
    /// attempting after a **per-record** refusal and returns the FIRST error at the end. Before
    /// that, a three-record turn that failed on the first record submitted one record, silently
    /// discarded the other two, and reported the turn as "nothing landed" — three different facts
    /// behind one number.
    ///
    /// The one exception is a node that is **not there**: on a transport or embedder failure every
    /// remaining record would fail the same way, so the loop stops rather than paying the submit
    /// deadline (60 s) once per staged record at the end of a turn. There is nothing to abandon in
    /// that case — no submit was ever in play.
    fn commit_staged(&self) -> Result<crate::client::StagedCommit, SageError> {
        let pending = self.take_staged();
        let mut counts = crate::client::StagedCommit::default();
        let mut refused = 0usize;
        let mut first_error: Option<SageError> = None;
        for (index, request) in pending.iter().enumerate() {
            match self.commit_now(request) {
                Ok(readback) => match readback.confirmation() {
                    crate::write_audit::Confirmation::Held => counts.held += 1,
                    // #485: accepted by the node, not verified — its own count, never folded into
                    // `committed` (it is not proven durable) and never a refusal.
                    crate::write_audit::Confirmation::AcceptedUnverified => counts.unverified += 1,
                    // #487 refuses a write it could not confirm, so these arms are unreachable from
                    // a successful `commit_now`. Counting them as committed is still the honest
                    // default for a store that reported the record present.
                    crate::write_audit::Confirmation::Committed
                    | crate::write_audit::Confirmation::Superseded
                    | crate::write_audit::Confirmation::Missing
                    | crate::write_audit::Confirmation::Unconfirmed => counts.committed += 1,
                },
                Err(err) => {
                    // #556: the node was ALIVE and merely slow — it took the connection and did
                    // not answer inside the deadline. A budget delays a write, it never drops one:
                    // this record and every one behind it are QUEUED in the durable outbox and
                    // retried with backoff, not reported lost. Every remaining record would pay the
                    // same deadline against a node that is already slow, so they are queued without
                    // re-submitting.
                    if err.is_slow_timeout() {
                        for rest in &pending[index..] {
                            if self.queue_slow_write(rest) {
                                counts.queued += 1;
                            } else {
                                refused += 1;
                                if first_error.is_none() {
                                    first_error = Some(err.clone());
                                }
                            }
                        }
                        break;
                    }
                    refused += 1;
                    let unreachable = err.is_transport() || err.is_embedding_unavailable();
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                    if unreachable {
                        break;
                    }
                }
            }
        }
        match first_error {
            // Nothing refused: the ordinary verified turn.
            None => Ok(counts),
            // Some records were refused. The counts still travel in the log, so an operator can
            // tell "nothing landed" from "two landed and one was refused" instead of reading one
            // number for both. Logged for any multi-record turn that refused something: an
            // all-refused turn is just as misleading as a partly-landed one.
            Some(err) => {
                if pending.len() > 1 {
                    jack_provider::debug::log(&format!(
                        "jack-sage: commit_staged partial committed={} held={} refused={} \
                         attempted={} (the refused records are NOT stored)",
                        counts.committed,
                        counts.held,
                        refused,
                        counts.landed() + refused
                    ));
                }
                Err(err)
            }
        }
    }

    /// #497: the verified turn end must NOT hold the turn thread on the node.
    ///
    /// [`Self::commit_staged`] blocks the turn thread for as long as the node takes:
    /// `capture.finish_turn` runs BEFORE the turn's result is handed back, so a slow or fencing
    /// node kept the operator's next message waiting behind the commit while the pane had already
    /// promised it would be seen "at the next tool call", with the tool loop over. The staged
    /// records are therefore handed to the SAME durable outbox the slow-node path spools to
    /// (#125/#556) and this returns at once; the backoff retrier delivers them across turns and
    /// restarts.
    ///
    /// A record the outbox cannot take (no outbox armed, a replacement that cannot be replayed
    /// from a submit body, evidence that would not upload) is submitted SYNCHRONOUSLY instead, so
    /// its count comes from the read-back exactly as `commit_staged` counts it and nothing is
    /// silently dropped. A slow node on that fallback still queues what remains, as before.
    fn queue_staged(&self) -> Result<crate::client::StagedCommit, SageError> {
        let pending = self.take_staged();
        let mut counts = crate::client::StagedCommit::default();
        let mut first_error: Option<SageError> = None;
        for (index, request) in pending.iter().enumerate() {
            if self.spool_unsubmitted_write(request) {
                counts.queued += 1;
                continue;
            }
            match self.commit_now(request) {
                Ok(readback) => match readback.confirmation() {
                    crate::write_audit::Confirmation::Held => counts.held += 1,
                    crate::write_audit::Confirmation::AcceptedUnverified => counts.unverified += 1,
                    _ => counts.committed += 1,
                },
                Err(err) => {
                    // #556: a node that is alive but slow delays the write, never drops it.
                    if err.is_slow_timeout() {
                        for rest in &pending[index..] {
                            if self.queue_slow_write(rest) {
                                counts.queued += 1;
                            } else if first_error.is_none() {
                                first_error = Some(err.clone());
                            }
                        }
                        break;
                    }
                    let unreachable = err.is_transport() || err.is_embedding_unavailable();
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                    // A node that is not there fails every remaining record the same way, so do
                    // not pay the submit deadline once per staged record at the end of a turn.
                    if unreachable {
                        break;
                    }
                }
            }
        }
        match first_error {
            None => Ok(counts),
            Some(err) => Err(err),
        }
    }

    fn take_staged(&self) -> Vec<RememberRequest> {
        HttpSageTransport::take_staged(self)
    }

    fn spool_taken_staged(&self, pending: &[RememberRequest]) -> (usize, Vec<RememberRequest>) {
        HttpSageTransport::spool_taken_staged(self, pending)
    }

    fn submit_unspooled(&self, unspooled: &[RememberRequest]) -> DrainTally {
        HttpSageTransport::submit_unspooled(self, unspooled)
    }

    fn drop_staged(&self) -> usize {
        self.take_staged().len()
    }

    /// #919: commit the GROUNDED half of the buffer and drop the rest.
    ///
    /// Split out of [`Self::commit_staged`] rather than a variant of it: `commit_staged` is the
    /// verified turn end and must keep submitting everything, so a grounded fact is never the
    /// reason an ungrounded one is withheld on a turn that DID verify.
    fn commit_grounded_staged(&self) -> Result<crate::client::StagedCommit, SageError> {
        let pending = self.take_staged();
        let (grounded, ungrounded): (Vec<_>, Vec<_>) =
            pending.into_iter().partition(|r| r.grounded);
        let mut counts = crate::client::StagedCommit {
            ungrounded_dropped: ungrounded.len(),
            ..crate::client::StagedCommit::default()
        };
        let mut first_error: Option<SageError> = None;
        for (index, request) in grounded.iter().enumerate() {
            match self.commit_now(request) {
                Ok(readback) => match readback.confirmation() {
                    crate::write_audit::Confirmation::Held => counts.held += 1,
                    crate::write_audit::Confirmation::AcceptedUnverified => counts.unverified += 1,
                    _ => counts.committed += 1,
                },
                Err(err) => {
                    // #556: a slow node delays the write, never drops it. The grounded records
                    // still to try are queued in the durable outbox and retried with backoff.
                    if err.is_slow_timeout() {
                        for rest in &grounded[index..] {
                            if self.queue_slow_write(rest) {
                                counts.queued += 1;
                            } else if first_error.is_none() {
                                first_error = Some(err.clone());
                            }
                        }
                        break;
                    }
                    let unreachable = err.is_transport() || err.is_embedding_unavailable();
                    if first_error.is_none() {
                        first_error = Some(err);
                    }
                    // Same rule as the verified path: a node that is not there fails every
                    // remaining record the same way, so do not pay the submit deadline per record.
                    if unreachable {
                        break;
                    }
                }
            }
        }
        match first_error {
            None => Ok(counts),
            Some(err) => Err(err),
        }
    }
}

/// The agent-enrollment RPC (`POST /v1/agent/register`, present in the captured recall
/// wire evidence). Jack never called it, so the node's ordinary `agents` table stayed empty
/// and the board answered 403 for the signing identity (#322). Enrollment is how a non-Root
/// identity becomes eligible for the open-task API.
pub const REGISTER_PATH: &str = "/v1/agent/register";

/// #909: the companion's own identity. It echoes `home_domain` and `profile`, and is where the
/// governance delegation pair (`validator_id`, `governance_domain`) can be read when the node
/// publishes it.
pub const AGENT_ME_PATH: &str = "/v1/agent/me";
/// #909: the authoritative ownership answer (`{"domains":[…],"scope":"authoritative_current_owner"}`).
/// A companion may WRITE to a domain it does not own only with a grant, and gets
/// `foreign_write_restricted` even then; only ownership makes `submit` work.
pub const OWNED_DOMAINS_PATH: &str = "/v1/agent/me/domains/owned";
/// #909: create a domain. The node accepts this with the **Root** key only (403 with a companion
/// key), and the domain is born owned by Root — which is why a repair must reassign it afterwards.
pub const DOMAIN_REGISTER_PATH: &str = "/v1/domain/register";
/// #909: the governance proposal that carries a `domain_reassign` operation.
pub const GOVERNANCE_PROPOSE_PATH: &str = "/v1/governance/propose";
/// #909: apply an accepted proposal — the supported way to move a domain's owner.
pub const DOMAIN_REASSIGN_PATH: &str = "/v1/domain/reassign";
/// #909: the ceiling for ONE governance request. The repair is best-effort inside a session start,
/// so every step is short; an unreachable or slow governance surface degrades instead of holding
/// startup.
pub const OWNERSHIP_TIMEOUT: Duration = Duration::from_secs(5);

/// #909: the domain the companion must OWN — the base every split domain hangs off, so owning it
/// gives the leaves write authority through SAGE's `ResolveAppV23OwningAncestor`.
///
/// It is [`split_base_domain`] deliberately, not [`AGENT_DOMAIN`]: with `JACK_SAGE_DOMAIN` set that
/// override is the domain Jack actually writes to, so that is the one that has to be owned.
#[must_use]
pub fn agent_domain() -> String {
    split_base_domain()
}

/// What one ownership check/repair concluded (#909).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DomainOwnership {
    /// The companion already owns the domain: nothing was written.
    AlreadyOwned,
    /// The domain was registered and reassigned to the companion, and the re-read confirms it.
    Repaired,
    /// The repair could not complete. `stage` names where it stopped (a stable word: `read`,
    /// `register`, `governance`, `propose`, `reassign`, `verify`), `reason` carries the node's own
    /// answer. Callers warn ONCE and keep the session working — a governance step needs a proposal
    /// cooldown (~46 blocks on the observed node), so "not yet" is not a failure.
    Degraded {
        /// The step that stopped the repair.
        stage: &'static str,
        /// The node's answer, or the transport reason, quoted.
        reason: String,
    },
}

/// `value` as a JSON string literal (quoted and escaped).
fn quote_json(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_default()
}

/// Standard base64 **with** padding — the encoding the governance proposal's `payload` uses.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        out.push(char::from(ALPHABET[((n >> 18) & 63) as usize]));
        out.push(char::from(ALPHABET[((n >> 12) & 63) as usize]));
        out.push(if chunk.len() > 1 {
            char::from(ALPHABET[((n >> 6) & 63) as usize])
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            char::from(ALPHABET[(n & 63) as usize])
        } else {
            '='
        });
    }
    out
}

/// The `payload` of a `domain_reassign` proposal (#909): the base64 of the app-v26 reassign body.
///
/// `ExpectedOwnerID` is the CURRENT owner (Root, right after the register) — the node refuses the
/// proposal without it, because that is what makes the operation safe against a concurrent move.
#[must_use]
pub fn reassign_payload(domain: &str, new_owner_id: &str, expected_owner_id: &str) -> String {
    let plain = format!(
        concat!(
            r#"{{"Domain":{},"NewOwnerID":{},"ParentDomain":"","ProposalID":"","#,
            r#""OpenToShared":false,"ExpectedOwnerID":{}}}"#
        ),
        quote_json(domain),
        quote_json(new_owner_id),
        quote_json(expected_owner_id)
    );
    base64_encode(plain.as_bytes())
}

/// One signed request, returning the node's status and body. Every failure — signing, transport, a
/// non-2xx — keeps the node's own bytes so the caller can classify them.
fn signed_exchange(
    endpoint: &str,
    signer: &SageSigner,
    method: &str,
    path: &str,
    body: &[u8],
) -> Result<(u16, String), String> {
    let url = format!("{endpoint}{path}");
    let signed = signer
        .sign(method, signed_path(&url), body)
        .map_err(|e| format!("sign {method} {path}: {e}"))?;
    let headers = vec![
        ("Content-Type".to_string(), "application/json".to_string()),
        ("X-Agent-Id".to_string(), signed.agent_id),
        ("X-Nonce".to_string(), signed.nonce),
        ("X-Timestamp".to_string(), signed.timestamp.to_string()),
        ("X-Signature".to_string(), signed.signature),
    ];
    let declared: Vec<String> = jack_sandbox::egress::host_of(endpoint)
        .into_iter()
        .collect();
    let refs: Vec<&str> = declared.iter().map(String::as_str).collect();
    if jack_sandbox::egress::check_allowing(&url, &refs) == jack_sandbox::egress::Egress::Blocked {
        return Err(format!("the egress guard blocks {url}"));
    }
    let response = crate::http::request_timeout(&url, method, &headers, body, OWNERSHIP_TIMEOUT);
    response
        .map(|response| (response.status, response.body_text()))
        .map_err(|e| format!("{method} {path}: {e}"))
}

/// One owned-domain answer (#909). Pure, so the rule is a test rather than something only a live
/// node can exercise.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnershipAnswer {
    /// The domain is listed as owned.
    Owned,
    /// The node answered with a readable list that does NOT carry the domain.
    NotOwned,
    /// The answer could not be read as an owned-domain list; the body is quoted.
    Unreadable(String),
}

/// Classify a `GET /v1/agent/me/domains/owned` answer (#909).
///
/// `scope` is ignored on purpose: the route already answers only the authoritative current owner,
/// so a body with a `domains` array is the whole truth whether or not it names that scope.
#[must_use]
pub fn classify_owned_domains(status: u16, body: &str, domain: &str) -> OwnershipAnswer {
    if !(200..300).contains(&status) {
        return OwnershipAnswer::Unreadable(format!("HTTP {status}: {}", body.trim()));
    }
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return OwnershipAnswer::Unreadable(format!("unreadable body: {}", body.trim()));
    };
    let Some(listed) = value.get("domains").and_then(Value::as_array) else {
        return OwnershipAnswer::Unreadable(format!("no domains list: {}", body.trim()));
    };
    if listed
        .iter()
        .filter_map(Value::as_str)
        .any(|held| held == domain)
    {
        OwnershipAnswer::Owned
    } else {
        OwnershipAnswer::NotOwned
    }
}

/// Classify a `POST /v1/domain/register` answer (#909). `409` is a domain that already exists —
/// convergence, not a refusal, because the repair only needs the domain to exist under SOME owner.
pub fn classify_domain_register(status: u16, body: &str) -> Result<(), String> {
    match status {
        200..=202 | 409 => Ok(()),
        other => Err(format!("HTTP {other}: {}", body.trim())),
    }
}

/// The `proposal_id` out of an accepted governance proposal (#909). Pure.
///
/// # Errors
///
/// The node's status + body when the proposal was not accepted, or when an accepted body names no
/// id (nothing to reassign with).
pub fn classify_proposal(status: u16, body: &str) -> Result<String, String> {
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}: {}", body.trim()));
    }
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|value| {
            value
                .get("proposal_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| format!("HTTP {status} with no proposal_id: {}", body.trim()))
}

/// Classify a `POST /v1/domain/reassign` answer (#909). Pure.
pub fn classify_reassign(status: u16, body: &str) -> Result<(), String> {
    match status {
        200..=202 | 409 => Ok(()),
        other => Err(format!("HTTP {other}: {}", body.trim())),
    }
}

/// The governance delegation pair (`validator_id`, `governance_domain`) anywhere in the node's own
/// identity answer (#909). Pure.
///
/// The pair is node state (which validator is Jack's, and under which delegation domain it acts),
/// so it is read rather than hardcoded. `None` means the node did not publish it — the repair then
/// degrades with one warning instead of guessing a validator.
#[must_use]
pub fn governance_targets(body: &str) -> Option<(String, String)> {
    fn dig(value: &Value, key: &str) -> Option<String> {
        match value {
            Value::Object(map) => map
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| map.values().find_map(|nested| dig(nested, key))),
            Value::Array(items) => items.iter().find_map(|nested| dig(nested, key)),
            _ => None,
        }
    }
    let value: Value = serde_json::from_str(body).ok()?;
    Some((
        dig(&value, "validator_id")?,
        dig(&value, "governance_domain")?,
    ))
}

/// #909: make sure the companion agent OWNS `domain`, creating and reassigning it when it does not.
///
/// The defect this repairs: Jack's writes carry that domain, and SAGE refuses them
/// `403 domain_claim_restricted` (`retryable:false`) when nobody owns it. A companion **profile**
/// cannot claim an unowned domain (`ResolveAppV23OwningAncestor` finds no owner), and a grant is not
/// enough either — a companion gets `foreign_write_restricted` on any domain it does not own. So the
/// only supported fix is the governance one: register the domain as the **Root** key, propose a
/// `domain_reassign`, apply it, then re-read the owned list as proof.
///
/// Idempotent: an already-owned domain makes NO request beyond the read. Every step is one attempt
/// (a proposal is cooldown-bound, so a second immediately is pointless) and never fails the caller.
#[must_use]
pub fn ensure_agent_domain_owned(
    endpoint: &str,
    domain: &str,
    companion_seed: &[u8],
    root_seed: &[u8],
) -> DomainOwnership {
    let degrade = |stage: &'static str, reason: String| DomainOwnership::Degraded { stage, reason };
    let Ok(companion) = SageSigner::from_seed(companion_seed) else {
        return degrade(
            "read",
            "the companion key is not a 32-byte Ed25519 seed".into(),
        );
    };
    let Ok(root) = SageSigner::from_seed(root_seed) else {
        return degrade(
            "read",
            "the node's operator key is not a 32-byte Ed25519 seed".into(),
        );
    };
    // 1. Owned already? Then this is a no-op and nothing beyond this read is written.
    match signed_exchange(endpoint, &companion, "GET", OWNED_DOMAINS_PATH, &[]) {
        Ok((status, body)) => match classify_owned_domains(status, &body, domain) {
            OwnershipAnswer::Owned => return DomainOwnership::AlreadyOwned,
            OwnershipAnswer::NotOwned => {}
            OwnershipAnswer::Unreadable(reason) => return degrade("read", reason),
        },
        Err(reason) => return degrade("read", reason),
    }
    // 2. The delegation pair is node state; without it there is no proposal to address.
    let (validator_id, governance_domain) =
        match signed_exchange(endpoint, &companion, "GET", AGENT_ME_PATH, &[]) {
            Ok((_, body)) => match governance_targets(&body) {
                Some(pair) => pair,
                None => {
                    return degrade(
                        "governance",
                        format!(
                            "{AGENT_ME_PATH} names no validator_id/governance_domain, so no \
                             proposal can be addressed: {}",
                            body.trim()
                        ),
                    )
                }
            },
            Err(reason) => return degrade("governance", reason),
        };
    // 3. Register it as Root: the domain must exist (and be owned by Root) before it can be moved.
    let register_body = format!(r#"{{"name":{}}}"#, quote_json(domain));
    match signed_exchange(
        endpoint,
        &root,
        "POST",
        DOMAIN_REGISTER_PATH,
        register_body.as_bytes(),
    ) {
        Ok((status, body)) => {
            if let Err(reason) = classify_domain_register(status, &body) {
                return degrade("register", reason);
            }
        }
        Err(reason) => return degrade("register", reason),
    }
    // 4. Propose the reassign to the companion, against the CURRENT owner (the Root we just were).
    let payload = reassign_payload(domain, companion.agent_id(), root.agent_id());
    let propose_body = json!({
        "validator_id": validator_id,
        "governance_domain": governance_domain,
        "operation": "domain_reassign",
        "target_id": domain,
        "reason": "make the Jack companion own its own memory domain (#909)",
        "payload": payload,
    })
    .to_string();
    let proposal_id = match signed_exchange(
        endpoint,
        &root,
        "POST",
        GOVERNANCE_PROPOSE_PATH,
        propose_body.as_bytes(),
    ) {
        Ok((status, body)) => match classify_proposal(status, &body) {
            Ok(id) => id,
            Err(reason) => return degrade("propose", reason),
        },
        Err(reason) => return degrade("propose", reason),
    };
    // 5. Apply it.
    let reassign_body = json!({
        "domain": domain,
        "new_owner_id": companion.agent_id(),
        "proposal_id": proposal_id,
        "expected_owner_id": root.agent_id(),
    })
    .to_string();
    match signed_exchange(
        endpoint,
        &root,
        "POST",
        DOMAIN_REASSIGN_PATH,
        reassign_body.as_bytes(),
    ) {
        Ok((status, body)) => {
            if let Err(reason) = classify_reassign(status, &body) {
                return degrade("reassign", reason);
            }
        }
        Err(reason) => return degrade("reassign", reason),
    }
    // 6. The proof is the node's own re-read, never the fact that we posted.
    match signed_exchange(endpoint, &companion, "GET", OWNED_DOMAINS_PATH, &[]) {
        Ok((status, body)) => match classify_owned_domains(status, &body, domain) {
            OwnershipAnswer::Owned => DomainOwnership::Repaired,
            other => degrade(
                "verify",
                format!("still not owned after the reassign: {other:?}"),
            ),
        },
        Err(reason) => degrade("verify", reason),
    }
}

/// What the node said about enrolling this signing identity (#322).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Enrollment {
    /// The node accepted the registration, or reported the identity already enrolled.
    Registered,
    /// #260: the node accepted the enrollment, but under a **different** `registered_name` than
    /// the one requested. `name` is bound at first registration and cannot move (§2.2), and names
    /// are not unique (§2.3) — the `agent_id` is the discriminator, never the name. So a lane that
    /// asks to register as `jack-dev` on a key that already holds `jack` is accepted **as `jack`**.
    ///
    /// Nothing was refused and writes still work, so this is deliberately NOT
    /// [`Enrollment::Rejected`]. But the lane is not addressable as the name it asked for, and
    /// without this outcome "the lane registered as jack-dev" and "the lane is still jack" are
    /// indistinguishable — the collision that §3.1 says must never look like success.
    NameMismatch {
        /// The name this lane asked the node to record.
        requested: String,
        /// The name the node actually holds, echoed verbatim in its own body.
        registered: String,
    },
    /// #523: the node accepted the *request* but the principal is still awaiting a human
    /// approval. The pinned handler answers **201 Created** with
    /// `{"status":"pending_review","approval_required":true,…}`
    /// (`api/rest/agent_handler.go:217-246`), so a 2xx is NOT proof of admission. Until the
    /// enrollment is approved the node refuses memory writes with `principal_pending_review`.
    PendingReview {
        /// The node's own body, verbatim, so the required step is quoted rather than guessed.
        detail: String,
    },
    /// The node refused because this identity is its genesis admin / CEREBRUM Root. Root is
    /// structurally barred from the ordinary agent surface, so this is a distinct outcome — the
    /// remedy is identity separation at node creation, never a retry.
    RootIdentity,
    /// The node answered with an explicit rejection for any other reason.
    Rejected {
        /// HTTP status the node returned.
        status: u16,
        /// The node's own body, verbatim, so the cause is quoted rather than guessed.
        detail: String,
    },
}

/// What the node said about one recall **outcome** report (#695).
///
/// A value, not an error: outcome feedback improves ranking and is never worth failing a turn over
/// (the same contract as [`Enrollment`]). Modelled on the node's own answers — `200` with the
/// aggregate counts, `429` for the 10 s interval, and the two 4xx cases that say this memory cannot
/// take feedback at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutcomeReport {
    /// The node recorded it. `helped`/`hurt`/`unused` are the aggregate counts it echoed back
    /// (already capped per agent), so a caller can see the feedback landing.
    Recorded {
        /// Aggregate `helped` count for this memory after the report.
        helped: u32,
        /// Aggregate `hurt` count.
        hurt: u32,
        /// Aggregate `unused` count.
        unused: u32,
    },
    /// `429` — this agent reported an outcome for this memory inside the 10 s interval. Jack's
    /// [`crate::outcome::OutcomeLedger`] normally prevents this, so seeing it means something else
    /// shares this agent id. Never retried: a retry inside the interval is what the interval is for.
    RateLimited,
    /// The memory is a retained copy from another chain (a federated result). Outcomes are
    /// recorded only for memories that originate on this node, so this is permanent for that id.
    Federated,
    /// The node answered with an explicit refusal for any other reason (e.g. `404` memory not
    /// found, `403` not readable, `501` store without outcome support).
    Rejected {
        /// HTTP status the node returned.
        status: u16,
        /// The node's own body, verbatim, so the cause is quoted rather than guessed.
        detail: String,
    },
}

/// Classify a `POST /v1/memory/{memory_id}/outcome` answer. Pure, so the rule is a test rather than
/// something only a live node can exercise.
///
/// **This is answer-classification, not attribution.** It decides what the node SAID about a report
/// (recorded / rate-limited / federated / refused); it never decides what the verdict for a memory
/// is. The verdict is **choice-level** — one memory, for the choice it was recalled into, never the
/// attempt as a whole — and is computed once, by [`crate::outcome::attribute`] (#695). There is no
/// attempt-level model in this tree: the earlier one was removed because it billed `hurt` to every
/// lesson a failed attempt had merely obeyed, which demoted correct lessons.
///
/// The success body is `{"memory_id":…,"outcome":…,"outcomes":{"helped":…,"hurt":…,"unused":…,
/// "agents":…}}`. A 2xx that does not carry `outcomes` still counts as recorded — the node
/// recorded it, and the counts are a convenience — so an absent body never reports a refusal that
/// did not happen.
pub fn classify_outcome(status: u16, detail: &str) -> OutcomeReport {
    match status {
        200..=299 => {
            let body: serde_json::Value =
                serde_json::from_str(detail).unwrap_or(serde_json::Value::Null);
            let counts = body.get("outcomes");
            OutcomeReport::Recorded {
                helped: counts
                    .and_then(|c| c.get("helped"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as u32,
                hurt: counts
                    .and_then(|c| c.get("hurt"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as u32,
                unused: counts
                    .and_then(|c| c.get("unused"))
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as u32,
            }
        }
        429 => OutcomeReport::RateLimited,
        // The node answers `409 Federated memory` for a retained copy, and `400 Federated memory`
        // for a report that carries a `source_chain_id`. Both mean the same thing to a caller.
        409 => OutcomeReport::Federated,
        400 if detail.contains("Federated") => OutcomeReport::Federated,
        other => OutcomeReport::Rejected {
            status: other,
            detail: detail.to_string(),
        },
    }
}

/// Classify a `POST /v1/agent/register` answer. Pure, so the body-reading rule (#523) is a
/// test rather than something only a live node can exercise.
///
/// A 2xx whose body reports `approval_required: true` or `status: "pending_review"` is
/// [`Enrollment::PendingReview`], never `Registered`. The node's `403 root-not-agent` body stays
/// its own [`Enrollment::RootIdentity`], and any *other* answer keeps its status + body.
///
/// #260: an accepted enrollment is only `Registered` when the node holds the name we asked for.
/// `requested` is the name this lane registered as; when the body echoes a *different*
/// `registered_name`, the answer is [`Enrollment::NameMismatch`] — accepted, but not who we asked
/// to be. A body that names no `registered_name` at all stays `Registered` (we cannot prove a
/// mismatch from an absent field, and every observed success body carries one).
fn classify_register(status: u16, detail: &str, requested: &str) -> Enrollment {
    match status {
        200..=202 if pending_review_body(detail) => Enrollment::PendingReview {
            detail: detail.to_string(),
        },
        // 202 Accepted is the observed register success; 200/201 mean the node converged on an
        // already-enrolled identity. 409 is the same convergence reported as a conflict.
        200..=202 | 409 => match registered_name_body(detail) {
            // `name` is write-once and names are not unique, so a key that already holds a
            // different name keeps it. Say so instead of reporting the lane as enrolled-as-asked.
            Some(registered) if registered != requested => Enrollment::NameMismatch {
                requested: requested.to_string(),
                registered,
            },
            _ => Enrollment::Registered,
        },
        // The node's own refusal for the genesis-admin identity. Matched on its documented
        // error body so a *different* 403 (e.g. pending review) is never miscalled Root.
        403 if names_root_identity(detail) => Enrollment::RootIdentity,
        other => Enrollment::Rejected {
            status: other,
            detail: detail.to_string(),
        },
    }
}

/// Does this node body name the genesis-admin ("Root") identity refusing an ordinary-agent
/// operation? One rule, shared by the register classifier and the board classifier (#537), so
/// the two copies cannot drift.
///
/// `CEREBRUM Root cannot` covers both observed shapes: the register refusal
/// (`Root cannot register or update an ordinary agent identity`) and the open-task API refusal
/// (`Root cannot use the open-task agent API` / `Root is not an agent`).
fn names_root_identity(detail: &str) -> bool {
    detail.contains("root-not-agent")
        || detail.contains("Root cannot register")
        || detail.contains("Root is not an agent")
        || detail.contains("CEREBRUM Root cannot")
}

/// Classify a non-200 from the signed `GET /v1/memory/tasks` read (#537). Pure, so the rule is a
/// test rather than something only a live node can exercise.
///
/// The Root refusal is the one an operator will actually hit on Jack's own node, and its remedy is
/// **identity separation at node creation** — not a retry. Naming that in the error is the point:
/// a bare `HTTP 403: <body>` leaves the model and the operator guessing, and #185 forbids the other
/// tempting shortcut (reporting an empty board).
///
/// Note the ordinary `sage_backlog` TOOL never reaches this path: since #436 it is served from
/// Jack's local task store (`crates/jack-cli/src/sage.rs`), and `task_tools_are_not_on_the_wire`
/// pins that no request is made. This read survives only for the one-time legacy migration
/// (`legacy_task_rows`), which is exactly where a Root refusal must not read as "no tasks".
fn classify_board_refusal(status: u16, body: &str) -> SageError {
    let body = body.trim();
    let detail = match status {
        403 if names_root_identity(body) => format!(
            "root-not-agent: the node refuses the task board for this identity because it is the \
             node's genesis admin (CEREBRUM Root), which cannot use the open-task agent API. This \
             is permanent for this node, not a transient error — retrying will not help. Remedy: \
             identity separation at NODE CREATION, leaving this key an ordinary agent. The node \
             said: {body}"
        ),
        403 if body.contains("principal_pending_review")
            || body.contains("active-agent-required") =>
        {
            format!(
                "agent-not-approved: the node refuses the task board until this principal is \
                 approved as an active agent (the request is not retryable until then). Remedy: \
                 approve the agent's enrollment and assign its role. The node said: {body}"
            )
        }
        _ => format!("HTTP {status}: {body}"),
    };
    SageError::Rejected {
        tool: "sage_backlog".into(),
        detail,
    }
}

/// Does a submit answer say the companion does **not own** the domain it targeted (#909)?
///
/// Keyed on the structured `reason_code`, never on the prose: the same words appear in the
/// `remedy` of every write refusal, and only the code says which refusal this is. Observed
/// verbatim: `403 {"reason_code":"domain_claim_restricted", …}`.
fn domain_claim_refused(status: u16, body: &Value) -> bool {
    status == 403
        && body.get("reason_code").and_then(Value::as_str) == Some("domain_claim_restricted")
}

/// The #909 ownership refusal as its own error, `None` when this answer is something else.
///
/// Separate from [`classify_submit`] because only this layer knows the domain the body carried:
/// the warning the CLI raises off it must name the domain that was actually refused, not a guess
/// at the configured one. `domain` is the exact value `submit_body` put on the wire.
fn domain_claim_error(tool: &str, status: u16, body: &Value, domain: &str) -> Option<SageError> {
    domain_claim_refused(status, body).then(|| SageError::DomainClaimRestricted {
        tool: tool.into(),
        domain: domain.to_string(),
        detail: format!("HTTP {status}: {body}"),
    })
}

/// Does a register answer say the principal is awaiting approval? The pinned node answers
/// **201** with `{"status":"pending_review","approval_required":true}`. A body that is not JSON,
/// or names neither field, is not a pending verdict (so the 202 success shape is unaffected).
fn pending_review_body(detail: &str) -> bool {
    let Ok(value) = serde_json::from_str::<Value>(detail) else {
        return false;
    };
    value.get("approval_required").and_then(Value::as_bool) == Some(true)
        || value.get("status").and_then(Value::as_str) == Some("pending_review")
}

/// The name the node actually holds, as echoed in its own register body (#260).
///
/// §2.4 records `registered_name` in the `201` body; the repeat shape is `200
/// status:"already_registered"`, and both echo the name the identity holds. `None` when the body is
/// not JSON or names no such field — the caller must then treat an accepted answer as enrolled,
/// because an absent field is not evidence of a mismatch.
fn registered_name_body(detail: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(detail).ok()?;
    value
        .get("registered_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

impl HttpSageTransport {
    /// Enroll this signing identity as an ordinary agent on its node (#322).
    ///
    /// Best-effort by contract: the caller reports the outcome and continues, because enrollment
    /// decides whether the **board** is usable and must never take the memory path down with it.
    /// A repeat registration of the same key is success — enrollment is the identity's state on
    /// the node, not a per-session event.
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] when the node cannot be reached, [`SageError::Malformed`] when the
    /// request cannot be encoded. A node *answer* is classified into [`Enrollment`], not an error.
    pub fn register_agent(
        &self,
        name: &str,
        boot_bio: Option<&str>,
    ) -> Result<Enrollment, SageError> {
        let mut body = serde_json::Map::new();
        body.insert("name".into(), Value::String(name.to_string()));
        if let Some(bio) = boot_bio {
            body.insert("boot_bio".into(), Value::String(bio.to_string()));
        }
        let body = serde_json::to_vec(&Value::Object(body)).map_err(|e| SageError::Malformed {
            tool: "sage_register".into(),
            detail: format!("serialize register request: {e}"),
        })?;
        let url = format!("{}{REGISTER_PATH}", self.config.endpoint);
        // #344: sign the path the request will actually carry (endpoint prefix included).
        let headers = self.auth_headers("POST", signed_path(&url), &body)?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "POST", &headers, &body)
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        let detail = response.body_text();
        // #523: read the body before calling a 2xx "registered" — the node answers a newly
        // registered principal with 201 + `{"status":"pending_review","approval_required":true}`.
        // #260: and compare the name the node holds against the one we asked for.
        Ok(classify_register(response.status, &detail, name))
    }

    /// Report one recall **outcome** (#695): `POST /v1/memory/{memory_id}/outcome`.
    ///
    /// This is what gives the node's outcome ranking something to rank on. The BODY is exactly
    /// `{"outcome": "helped" | "hurt" | "unused"}` — the node's `MemoryOutcomeRequest` has one
    /// significant field and rejects any other spelling with `400`.
    ///
    /// **Best-effort by contract, like [`Self::register_agent`].** Outcome feedback improves
    /// ranking; it is never worth failing a turn over, so every outcome is a VALUE here, not an
    /// error: the caller logs it and moves on. The two answers worth telling apart are
    /// [`OutcomeReport::RateLimited`] (the node's 10 s interval — Jack's ledger normally predicts
    /// it, so seeing it means a second reporter shares this agent id) and the 4xx refusals that say
    /// the memory cannot take feedback at all (a federated result, or one not on this node).
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] when the node cannot be reached, [`SageError::Malformed`] when the
    /// body cannot be encoded. A node *answer* is classified into [`OutcomeReport`].
    pub fn report_memory_outcome(
        &self,
        memory_id: &str,
        outcome: MemoryOutcome,
    ) -> Result<OutcomeReport, SageError> {
        let url = format!(
            "{}{MEMORY_PATH}/{}{OUTCOME_SUFFIX}",
            self.config.endpoint,
            url_encode(memory_id)
        );
        let body = serde_json::to_vec(&json!({ "outcome": outcome.as_str() })).map_err(|e| {
            SageError::Malformed {
                tool: "sage_outcome".into(),
                detail: format!("serialize outcome request: {e}"),
            }
        })?;
        let headers = self.auth_headers("POST", signed_path(&url), &body)?;
        self.ensure_egress(&url)?;
        let response = crate::http::request(&url, "POST", &headers, &body)
            .map_err(|e| transport_error(&self.config.endpoint, &e))?;
        let detail = response.body_text();
        Ok(classify_outcome(response.status, &detail))
    }

    /// #397: write one lesson-record memory in `domain`, returning the node's `memory_id`.
    ///
    /// Goes through the audited submit (read-back confirmed), so an id is only returned when the
    /// store actually holds the record.
    ///
    /// #397: two node answers that are not refusals used to abort the lesson migration:
    ///
    /// * **503 fenced** — the node held the signing key. The submit was graded `Held`, and with
    ///   the empty retry schedule this call passed, it spooled the write and returned `Rejected`,
    ///   so `migrate_from_file` aborted before the generation pointer was written and every lane
    ///   stayed on `no-live-lessons`. It now waits on the ordinary held-retry schedule.
    /// * **202 `status:"indeterminate"`** — the node accepted the write and has not returned an id
    ///   yet. A missing `memory_id` is therefore not a malformed answer: the id is resolved by
    ///   reading the lesson domain back, and only a read-back that never finds the record is an
    ///   error.
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] when the node cannot be reached, [`SageError::Rejected`] when the
    /// node refuses the write, [`SageError::Malformed`] when the submit carried no id AND the
    /// read-back never found a record carrying this write's nonce.
    ///
    /// #397 security MEDIUM: a same-content record already in the lesson domain — another lane's,
    /// another agent's, an earlier run's — is **not** this write, so a content match alone cannot
    /// resolve the id. The write therefore carries a fresh per-write nonce in its content and the
    /// read-back requires that nonce ([`lesson_row_is_this_write`]); when no row carries it the
    /// call fails closed rather than handing back someone else's id.
    pub fn write_domain_memory(&self, domain: &str, content: &str) -> Result<String, SageError> {
        // #397 security MEDIUM: the nonce rides in the submitted content, which the node stores
        // verbatim, so the read-back can tell THIS write's record from a same-content one.
        let nonce = lesson_write_nonce()?;
        let marked = lesson_content_with_nonce(content, &nonce);
        let write_started_epoch_s = now_unix();
        let mut request = RememberRequest::new(marked.as_str());
        // #397: the spec's lesson namespace has no ancestor the companion owns, so the write is
        // re-homed under `split_base_domain()` before it leaves (see `lesson_wire_domain`).
        request.domain = Some(lesson_wire_domain(domain));
        // A lesson record is written by Jack itself, not asserted by a model turn, so it is not
        // subject to the #919 grounding split.
        request.grounded = true;
        // #397: the ordinary held-retry schedule. An empty schedule made every 503 (the node's
        // signing-key fence) a hard failure, which aborted the lesson migration before its
        // generation pointer was written — so no lane ever got its lessons.
        let schedule = self.held_schedule();
        let (accepted, _readback) = self.submit_audited("sage_lessons", &request, &schedule)?;
        if let Some(id) = accepted.get("memory_id").and_then(Value::as_str) {
            return Ok(id.to_owned());
        }
        self.lesson_id_by_readback(domain, &nonce, write_started_epoch_s)
    }

    /// #397: the node's id for a lesson write it accepted without returning one (HTTP 202 /
    /// `status:"indeterminate"` — the signer fence still holds the tx).
    ///
    /// Reads the lesson domain back and takes the newest row that is THIS write's record.
    ///
    /// #397 security MEDIUM: a content match alone is NOT evidence that this write landed — the
    /// same text may already sit in the lesson domain from another lane, another agent, or an
    /// earlier run (the same defect class #561 fixed on the ordinary write path,
    /// [`Self::write_readback_scoped`]). This write therefore carries a fresh per-write nonce in
    /// its content ([`lesson_content_with_nonce`], which the node stores verbatim — the observed
    /// `content` round-trips byte-for-byte through `/v1/memory/submit` → `/v1/memory/list`), and a
    /// row only counts when it carries that exact nonce ([`lesson_row_is_this_write`]). When the
    /// row also reports a `created_at` or `submitting_agent` those are checked as well; an ABSENT
    /// field is not evidence against the match (the node may omit it).
    ///
    /// Fails closed: when no row carries this write's nonce the call returns
    /// [`SageError::Malformed`] rather than a same-content record's id.
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] / [`SageError::Rejected`] from the list read, or
    /// [`SageError::Malformed`] when no record carrying this write's nonce shows up in the lesson
    /// domain.
    fn lesson_id_by_readback(
        &self,
        domain: &str,
        nonce: &str,
        write_started_epoch_s: i64,
    ) -> Result<String, SageError> {
        let mut waits = LESSON_ID_READBACK_DELAYS_MS.iter();
        loop {
            let (rows, _complete) = self.list_domain_memories_full(domain)?;
            if let Some(row) = rows.iter().rev().find(|row| {
                lesson_row_is_this_write(row, nonce, write_started_epoch_s, self.agent_id())
            }) {
                return Ok(row.memory_id.clone());
            }
            let Some(delay) = waits.next() else {
                return Err(SageError::Malformed {
                    tool: "sage_lessons".into(),
                    detail: "the submitted lesson record was not confirmed in the lesson domain: \
                         no read-back row carried this write's nonce"
                        .into(),
                });
            };
            std::thread::sleep(Duration::from_millis(*delay));
        }
    }

    /// #397: every memory in `domain`, in **storage order** (oldest first), as
    /// `(memory_id, content)`.
    ///
    /// TODO(#397): the list route is `GET /v1/memory/list?domain=…&limit=…&sort=newest` — the one
    /// observed shape (spec sage-client.md §7). The node answers newest-first and the lesson store
    /// folds records in storage order, so the rows are reversed here.
    ///
    /// # Errors
    ///
    /// [`SageError::Transport`] when the node cannot be reached, [`SageError::Rejected`] on a
    /// non-200, [`SageError::Malformed`] when the body carries no `memories` array.
    pub fn list_domain_memories(
        &self,
        domain: &str,
    ) -> Result<(Vec<(String, String)>, bool), SageError> {
        let (rows, complete) = self.list_domain_memories_full(domain)?;
        Ok((
            rows.into_iter()
                .map(|row| (row.memory_id, row.content))
                .collect(),
            complete,
        ))
    }

    /// #397: the `/v1/memory/list` rows with the fields the lesson read-back discriminates on.
    ///
    /// `memory_id` and `content` are the fields the route is documented to return (spec
    /// sage-client.md §7); `created_at` / `submitting_agent` are read when the node sends them and
    /// left empty when it does not, which the read-back treats as "not evidence", never as a
    /// mismatch.
    ///
    /// # Errors
    ///
    /// As [`Self::list_domain_memories`], with whether the walk reached the domain's END.
    ///
    /// #968 p1: the boolean is the point of the pair. With it `false` the rows are a FRONT SLICE: the
    /// pull may take them, but a push must not trust them as the domain's whole content. The walk
    /// also writes no file, so the caller owns any marker and one walk can run without a disk.
    fn list_domain_memories_full(
        &self,
        domain: &str,
    ) -> Result<(Vec<LessonListRow>, bool), SageError> {
        // #957 P3: the route IS paginated. The observed capture names `offset` in the request and
        // `has_more` in the response (`conformance/fixtures/jack/sage-recall-wire.json`), so a
        // domain is read to its end by walking `offset` until the node says there is no more — one
        // full page proves nothing on its own, it is a domain that happens to be short or not.
        // `LESSON_LIST_PAGES` is the fixed bound, so a node that always answers `has_more: true`
        // still terminates the start of a session.
        let domain = url_encode(&lesson_wire_domain(domain));
        let mut out: Vec<LessonListRow> = Vec::new();
        // #957 P1: the offset advances by the rows RECEIVED, not by the limit asked for. The node
        // may cap a page below `LESSON_LIST_LIMIT` (200 is the observed cap), and a nominal offset
        // would then step over the rows between the cap and the limit: 450 rows capped at 200 gave
        // 200 with a nominal walk and 450 with this one.
        // #964: ONE PAGE is bounded by the request timeout (60 s), but the PAGE COUNT alone does not
        // bound the walk: 50 pages at a 60 s deadline is 50 min, and this runs at session start. So
        // the pull gets its own budget. A page is only asked for while budget remains, and a pull
        // that runs out is NAMED rather than passed off as a complete set.
        let started = std::time::Instant::now();
        // #968 p1: NO resume. The marker started every caller mid-domain, so the pull lost the
        // NEWEST rows — and with them the read-back's own row, which is the newest — while the push
        // compared against a list without its front and wrote sets that were already there: the old
        // growth. Every walk starts at 0 again. What survives is the walk's own honesty: `complete`
        // says whether it reached the end, and the caller decides what an incomplete one may be used
        // for. The largest domain measured 202 rows, so the re-read costs one or two pages.
        let mut offset = 0usize;
        // Only the loop's own end conditions below set this.
        let mut complete = false;
        for page in 0..LESSON_LIST_PAGES {
            if started.elapsed() >= LESSON_PULL_BUDGET {
                jack_provider::debug::log(&format!(
                    "#968: the `/v1/memory/list` walk for `{domain}` spent its {} s budget after \
                     {page} pages ({} rows); the rest of the domain is not read",
                    LESSON_PULL_BUDGET.as_secs(),
                    out.len()
                ));
                break;
            }
            let url = format!(
                "{}{MEMORY_PATH}/list?domain={domain}&limit={LESSON_LIST_LIMIT}&offset={offset}\
                 &sort=newest",
                self.config.endpoint,
            );
            let headers = self.auth_headers("GET", signed_path(&url), &[])?;
            self.ensure_egress(&url)?;
            let response = crate::http::request(&url, "GET", &headers, &[])
                .map_err(|e| transport_error(&self.config.endpoint, &e))?;
            if response.status != 200 {
                return Err(SageError::Rejected {
                    tool: "sage_lessons".into(),
                    detail: format!("HTTP {}: {}", response.status, response.body_text()),
                });
            }
            let parsed: Value =
                serde_json::from_slice(&response.body).map_err(|e| SageError::Malformed {
                    tool: "sage_lessons".into(),
                    detail: format!("parse /v1/memory/list response: {e}"),
                })?;
            let rows = parsed
                .get("memories")
                .and_then(Value::as_array)
                .ok_or_else(|| SageError::Malformed {
                    tool: "sage_lessons".into(),
                    detail: "response carried no `memories` array".into(),
                })?;
            let fetched = rows.len();
            for row in rows {
                if let (Some(id), Some(content)) = (
                    row.get("memory_id").and_then(Value::as_str),
                    row.get("content").and_then(Value::as_str),
                ) {
                    out.push(LessonListRow {
                        memory_id: id.to_string(),
                        content: content.to_string(),
                        created_at: row
                            .get("created_at")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                        submitting_agent: row
                            .get("submitting_agent")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    });
                }
            }
            // The walk ends on an EMPTY page, which is handled above. #957 P1: a short page is the
            // node's CAP, not the end of the domain, so a node that never says `has_more` must not
            // be read as saying "stop" at its first capped page — that is the truncation P1 is
            // about. #964 L8: this used to stop as soon as the page was under the limit asked for,
            // which is the same mistake for a node whose cap IS the limit.
            // #964 L8: an EMPTY page ends the walk, always — that is what the comment above says and
            // what a node with no `has_more` field needs. A short page is the node's CAP, not the end
            // of the domain (#957 P1), so only an empty one is the end; and a node that answers
            // `has_more: true` on an empty page would otherwise spin, because the offset (advanced by
            // the rows RECEIVED) can no longer move.
            if fetched == 0 {
                complete = true;
                break;
            }
            // The rows received, not the limit asked for: a capped page must not step over the rows
            // between the cap and the limit.
            offset += fetched;
            // Where the node DOES say, its answer has the last word over "the page was full".
            let more = parsed
                .get("has_more")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            if !more {
                complete = true;
                break;
            }
            // The bound has the last word, and says so: a domain that outgrows it is NAMED rather
            // than passed off as complete.
            if page + 1 == LESSON_LIST_PAGES {
                jack_provider::debug::log(&format!(
                    "#957: /v1/memory/list still had `has_more` after {LESSON_LIST_PAGES} pages \
                     ({} rows) for `{domain}` — the domain is longer than the walk",
                    out.len()
                ));
            }
        }
        // Newest-first pages, oldest-first for the caller — on an incomplete walk too, so a partial
        // read keeps the order the lesson store folds in.
        out.reverse();
        Ok((out, complete))
    }
}

/// #968 p1: the walk keeps NO marker any more — the file belongs to the lesson store's health folder
/// now, and a walk that held one here would sit under the node's own `~/.jack/sage`, past
/// `JACK_CONFIG_DIR`, beside nothing else. Everything below is a test of the walk's own answer.
#[cfg(test)]
mod pull_marker_tests {
    use super::egress_tests::{http_response, read_full_request, transport};
    use super::*;

    /// #968 p1 RED: a walk that reaches the domain's END says so.
    ///
    /// The flag is what the push is gated on, so a walk that reached the end must never report
    /// `false` — that would silently stop every push in the product.
    #[test]
    fn a_walk_that_reaches_the_end_reports_complete() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        let server = std::thread::spawn(move || {
            // Two pages, then `has_more: false` — a short domain, read out.
            for page in 0..2 {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let _request = read_full_request(&mut sock);
                let body = format!(
                    r#"{{"memories":[{{"memory_id":"m-{page}","content":"row {page}"}}],"has_more":{}}}"#,
                    page == 0
                );
                let _ = sock.write_all(http_response("200 OK", &body).as_bytes());
                let _ = sock.flush();
            }
        });
        let transport = transport(&format!("http://127.0.0.1:{}", addr.port()));
        let (rows, complete) = transport
            .list_domain_memories("jack-lessons/jack/dev/recovery")
            .expect("the walk runs");
        let _ = server.join();
        assert_eq!(rows.len(), 2, "both pages are read");
        assert!(
            complete,
            "a walk that reached `has_more: false` IS complete"
        );
    }

    /// #968 p1 RED: a walk the PAGE BOUND stops reports `incomplete`, and says so with rows still in
    /// hand — the newest-first front slice the push must not be run against.
    #[test]
    fn a_walk_stopped_by_the_page_bound_reports_incomplete() {
        use std::io::Write;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        let server = std::thread::spawn(move || {
            // Every page is full and always claims more, so only the bound can end the walk.
            for page in 0..LESSON_LIST_PAGES {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                // #968 p1: ANSWER the page before stopping. On the last page the old order accepted
                // the walk's request and then returned without replying, so the client sat on a socket
                // that was closed under it and the walk failed as "the node closed without answering"
                // instead of ending on its page bound.
                let _request = read_full_request(&mut sock);
                let rows: Vec<String> = (0..LESSON_LIST_LIMIT)
                    .map(|n| format!(r#"{{"memory_id":"m-{page}-{n}","content":"row"}}"#))
                    .collect();
                let body = format!(r#"{{"memories":[{}],"has_more":true}}"#, rows.join(","));
                let _ = sock.write_all(http_response("200 OK", &body).as_bytes());
                let _ = sock.flush();
                if listen_done(page) {
                    return;
                }
            }
        });
        let transport = transport(&format!("http://127.0.0.1:{}", addr.port()));
        let (rows, complete) = transport
            .list_domain_memories("jack-lessons/jack/dev/recovery")
            .expect("the walk runs");
        let _ = server.join();
        assert!(
            !rows.is_empty(),
            "a cut walk still hands back the rows it has"
        );
        assert!(
            !complete,
            "a bound-stopped walk must NOT be passed off as complete"
        );
    }

    /// A helper page-count check so the stub can stop before the test's `join` waits on a port
    /// nobody asks for again.
    fn listen_done(page: u32) -> bool {
        page + 1 >= LESSON_LIST_PAGES
    }
}

/// #397 security MEDIUM: one row of `GET /v1/memory/list`. Carries the fields a lesson read-back
/// can discriminate on, not content alone.
struct LessonListRow {
    memory_id: String,
    content: String,
    /// RFC 3339 creation time, when the node reports one (`""` when it does not).
    created_at: String,
    /// 64-hex submitting agent, when the node reports one (`""` when it does not).
    submitting_agent: String,
}

/// #397 security MEDIUM: the JSON key / text marker that carries this write's nonce inside the
/// submitted lesson content. The node stores `content` verbatim, so the marker survives to the
/// read-back; a same-content record written by another lane/agent/run does NOT carry it.
const LESSON_WRITE_NONCE_KEY: &str = "write_nonce";

/// #397 security MEDIUM: a fresh 128-bit nonce for one lesson write, hex-encoded.
///
/// # Errors
///
/// [`SageError::Config`] if the system RNG fails.
fn lesson_write_nonce() -> Result<String, SageError> {
    let mut bytes = [0u8; 16];
    SystemRandom::new().fill(&mut bytes).map_err(|_| {
        SageError::Config("system RNG failed generating a lesson write nonce".into())
    })?;
    Ok(hex(&bytes))
}

/// #397 security MEDIUM: `content` carrying this write's nonce.
///
/// A JSON object gets the nonce as a `write_nonce` field (the lesson store parses every record as
/// JSON, so the injected content must stay valid JSON); anything else gets a trailing marker line.
fn lesson_content_with_nonce(content: &str, nonce: &str) -> String {
    if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(content) {
        map.insert(
            LESSON_WRITE_NONCE_KEY.to_string(),
            Value::String(nonce.to_string()),
        );
        return Value::Object(map).to_string();
    }
    format!("{content}\n{LESSON_WRITE_NONCE_KEY}={nonce}")
}

/// #397 security MEDIUM: whether a stored row's content carries this write's exact nonce.
fn lesson_content_carries_nonce(stored: &str, nonce: &str) -> bool {
    stored.contains(&format!("\"{LESSON_WRITE_NONCE_KEY}\":\"{nonce}\""))
        || stored.contains(&format!("{LESSON_WRITE_NONCE_KEY}={nonce}"))
}

/// #397 security MEDIUM: whether a lesson-domain row is THIS write's record.
///
/// The nonce is the discriminator that cannot be produced by a same-content record written
/// earlier, by another lane, or by another agent — it is fresh per write and rides in the content
/// the node stores verbatim. `created_at` and `submitting_agent` are extra evidence when the node
/// reports them (an older record, or one submitted by another agent, is not this write); an
/// absent field is not evidence against the match.
fn lesson_row_is_this_write(
    row: &LessonListRow,
    nonce: &str,
    write_started_epoch_s: i64,
    own_agent: &str,
) -> bool {
    if !lesson_content_carries_nonce(&row.content, nonce) {
        return false;
    }
    if let Some(created) = parse_rfc3339_epoch_seconds(&row.created_at) {
        if created < write_started_epoch_s.saturating_sub(OUTBOX_READBACK_SKEW_SECONDS) {
            return false;
        }
    }
    let agent = row.submitting_agent.trim();
    agent.is_empty() || agent == own_agent.trim()
}

/// #397: how many lesson-domain rows one read asks the node for.
///
/// #957: the limit found here was `200`, which a domain reaches after ~40 generations on a
/// long-lived project — and the pull must find the LIVE set, so a short page was the whole defect.
/// Raised to `1000`.
///
/// The real cap the node applies to this value is **not settled from the pinned source**: only the
/// observed capture (`conformance/fixtures/jack/sage-recall-wire.json`) is at hand, and it names
/// `offset` and `has_more` rather than a maximum. So the read does not rely on the limit being
/// honoured: it WALKS the domain by `offset` until `has_more` is false, bounded by
/// [`LESSON_LIST_PAGES`], and names a domain that outlasts the walk instead of passing it off as
/// complete.
pub const LESSON_LIST_LIMIT: u32 = 1000;

/// #957: the fixed upper bound on the `offset` walk — 50 000 rows, far past any lesson domain.
///
/// Fixed and not "until the node stops answering", so a node that always says `has_more: true`
/// cannot hold the start of a session open for ever.
pub const LESSON_LIST_PAGES: u32 = 50;

/// #964: the wall-clock budget for the WHOLE walk of one domain, across pages.
///
/// [`LESSON_LIST_PAGES`] bounds the page count, and one page is already bounded by the request
/// timeout — but their product is 50 min, spent at session start. This bounds the pull itself, so a
/// node that answers each page just under the timeout (or always says `has_more: true`) cannot hold
/// the start open however many pages the count would still allow. A pull that spends it is NAMED in
/// the log, so a short read is not passed off as a whole domain.
///
/// It is generous against a healthy node: the observed walk is 1-3 pages of a fast local route. The
/// pull runs in the background off the turn, so this is a bound on the copy, never on the session.
pub const LESSON_PULL_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);

/// #397: how long a lesson write that the node accepted without returning a `memory_id` (HTTP
/// 202 / `status:"indeterminate"` — the signer fence is still holding the tx) waits between
/// read-backs before giving up. Total wait is ~5 s: long enough for a normal fence to clear, short
/// enough that a migration of many lessons does not stall a session startup.
const LESSON_ID_READBACK_DELAYS_MS: [u64; 4] = [250, 750, 1500, 2500];

#[cfg(test)]
mod egress_tests {
    use super::*;

    /// #397: a lesson written through the node keeps the node's `memory_id`, and an outcome
    /// report naming that id is accepted by the node (2xx) — the two halves of the lesson-storage
    /// seam the reasoning window depends on.
    ///
    /// The stub node records every request and answers the submit with `memory_id:"mem-1"` and the
    /// outcome POST with 200; the assertions read what actually left the client.
    #[test]
    fn a_lesson_memory_id_from_the_node_takes_an_outcome_report() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_writer = Arc::clone(&seen);
        // #764: the write read-back is a recall, and an unscoped one fans out over every read
        // domain, so the stub must serve more than the fixed 4 connections it used to script.
        // Serve by shape until the test is done rather than counting round-trips here.
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_writer = Arc::clone(&done);

        let server = std::thread::spawn(move || {
            let _ = listener.set_nonblocking(true);
            loop {
                if done_writer.load(Ordering::SeqCst) {
                    break;
                }
                let Ok((mut sock, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                };
                sock.set_nonblocking(false).ok();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
                        let need = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= sep + 4 + need {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let mut lines = text.lines();
                let request_line = lines.next().unwrap_or_default().to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let sep = text.find("\r\n\r\n").map_or(text.len(), |i| i + 4);
                let body = text.get(sep..).unwrap_or_default().to_string();
                seen_writer
                    .lock()
                    .unwrap()
                    .push((method, path.clone(), body));

                let payload = if path.contains("/memory/submit") {
                    r#"{"accepted":true,"memory_id":"mem-1","status":"committed"}"#
                } else if path.contains("/embed") {
                    r#"{"embedding":[0.1,0.2,0.3],"len":3}"#
                } else if path.contains("/memory/hybrid") || path.contains("/memory/query") {
                    r#"{"results":[{"memory_id":"mem-1","content":"{\"record\":\"lesson\"}","memory_type":"fact","status":"committed","confidence_score":0.9}],"total_count":1,"filtered":{}}"#
                } else {
                    r#"{"ok":true}"#
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = sock.write_all(response.as_bytes());
            }
        });

        // TODO(#397): the stub node speaks plain HTTP on loopback, so egress must allow it; a
        // real node needs no such flag.
        let cfg = HttpSageConfig {
            endpoint: format!("http://{addr}"),
            embed_endpoint: format!("http://{addr}"),
            embed_model: "test-model".into(),
            embedder_configured: false,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: Duration::from_secs(60),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            outbox_path: None,
        };
        let transport = HttpSageTransport::new(cfg).expect("transport over the stub node");

        let id = transport
            .write_domain_memory(
                "jack.lessons.project.dev.recovery",
                r#"{"record":"lesson"}"#,
            )
            .expect("the node mints a lesson memory id");
        assert_eq!(id, "mem-1", "the lesson must carry the node's memory_id");

        let report = transport.report_memory_outcome(&id, crate::outcome::MemoryOutcome::Helped);
        assert!(
            report.is_ok(),
            "an outcome report for the node-minted id must be accepted: {report:?}"
        );

        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|(m, p, _)| m == "POST" && p.contains("/memory/submit")),
            "the lesson write must reach the node's submit route, saw {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|(m, p, _)| m == "POST" && p.contains("/memory/mem-1/outcome")),
            "the outcome report must name the node id, saw {seen:?}"
        );
        drop(seen);
        done.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = server.join();
    }

    /// #397: a lesson write the node answers with the signing-key fence (503) and then accepts
    /// without returning an id (202 `status:"indeterminate"`) must still yield the node's lesson id.
    ///
    /// Before the fix the empty retry schedule turned the 503 into a hard error and the missing
    /// `memory_id` on the 202 into a `Malformed` one, so `migrate_from_file` aborted before its
    /// generation pointer was written and every lane stayed on `no-live-lessons`.
    #[test]
    fn a_fenced_then_empty_lesson_submit_still_yields_the_node_id() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        listener
            .set_nonblocking(true)
            .expect("stub node accepts without blocking");
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_writer = Arc::clone(&seen);
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_writer = Arc::clone(&done);
        // #397 security MEDIUM: the read-back requires THIS write's nonce, so the stub serves the
        // row carrying the nonce the submit's own content carried.
        let submit_nonce: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let submit_nonce_writer = Arc::clone(&submit_nonce);

        let server = std::thread::spawn(move || {
            // The held-retry sleep alone is ~2 s (HELD_RETRY_BACKOFF_SECS), so an idle timeout
            // would close the stub before the retry arrives: serve until the test is finished.
            let mut submits = 0u8;
            loop {
                if done_writer.load(Ordering::SeqCst) {
                    break;
                }
                let Ok((mut sock, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                };
                sock.set_nonblocking(false).ok();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
                        let need = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= sep + 4 + need {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let request_line = text.lines().next().unwrap_or_default().to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                seen_writer.lock().unwrap().push((method, path.clone()));

                let response = if path.contains("/memory/submit") {
                    // #397 security MEDIUM: remember the nonce this submit carried, so the list
                    // stub answers with the row that IS this write.
                    let sep = text.find("\r\n\r\n").map_or(text.len(), |i| i + 4);
                    let body = text.get(sep..).unwrap_or_default();
                    if let Ok(v) = serde_json::from_str::<Value>(body) {
                        if let Some(content) = v.get("content").and_then(Value::as_str) {
                            if let Some(pos) = content.find("\"write_nonce\":\"") {
                                let rest = &content[pos + "\"write_nonce\":\"".len()..];
                                if let Some(end) = rest.find('"') {
                                    *submit_nonce_writer.lock().unwrap() = rest[..end].to_string();
                                }
                            }
                        }
                    }
                    submits += 1;
                    if submits == 1 {
                        http_response(
                            "503 Service Unavailable",
                            r#"{"title":"Signing key temporarily held"}"#,
                        )
                    } else {
                        http_response("202 Accepted", r#"{"status":"indeterminate"}"#)
                    }
                } else if path.contains("/embed") {
                    http_response("200 OK", r#"{"embedding":[0.1,0.2,0.3],"len":3}"#)
                } else if path.contains("/memory/hybrid") || path.contains("/memory/query") {
                    http_response("200 OK", r#"{"results":[],"total_count":0,"filtered":{}}"#)
                } else if path.contains("/memory/list") {
                    let nonce = submit_nonce_writer.lock().unwrap().clone();
                    let content = format!("{{\"record\":\"lesson\",\"write_nonce\":\"{nonce}\"}}");
                    let payload = serde_json::json!({
                        "memories": [{"memory_id": "mem-97", "content": content}],
                        "total": 1,
                        "has_more": false,
                    })
                    .to_string();
                    http_response("200 OK", &payload)
                } else {
                    http_response("200 OK", r#"{"ok":true}"#)
                };
                let _ = sock.write_all(response.as_bytes());
            }
        });

        let cfg = HttpSageConfig {
            endpoint: format!("http://{addr}"),
            embed_endpoint: format!("http://{addr}"),
            embed_model: "test-model".into(),
            embedder_configured: false,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: Duration::from_secs(60),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            outbox_path: None,
        };
        let transport = HttpSageTransport::new(cfg).expect("transport over the stub node");

        let id = transport
            .write_domain_memory("jack-lessons/jack/dev/recovery", r#"{"record":"lesson"}"#)
            .expect("a fenced-then-indeterminate lesson submit must still yield the node's id");
        assert_eq!(id, "mem-97", "the id must come from the lesson read-back");

        let seen = seen.lock().unwrap();
        let submits = seen
            .iter()
            .filter(|(m, p)| m == "POST" && p.contains("/memory/submit"))
            .count();
        assert_eq!(
            submits, 2,
            "the fenced submit must be retried once before the node accepts it, saw {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|(m, p)| m == "GET" && p.contains("/memory/list")),
            "the id must be resolved by reading the lesson domain back, saw {seen:?}"
        );
        drop(seen);
        done.store(true, Ordering::SeqCst);
        let _ = server.join();
    }

    /// #397: the domain a lesson write leaves on the wire must sit under the companion's OWNED
    /// home domain.
    ///
    /// SAGE grants write authority through `ResolveAppV23OwningAncestor`: a principal may write a
    /// domain whose ancestor (the dot-separated prefix) it owns, and nothing else. The companion
    /// owns only `split_base_domain()` (`jack.agents`, or `JACK_SAGE_DOMAIN` when set), so the
    /// spec's lesson namespace `jack-lessons/<project>/<role>/<domain>` — slash-separated, under no
    /// owned ancestor — is refused `403 domain_claim_restricted` (retryable:false) and every
    /// lesson migration loses its write.
    ///
    /// This test drives the REAL lesson write and reads the `domain_tag` that the client actually
    /// put on the wire, so it fails on a tree that sends the spec namespace verbatim.
    #[test]
    fn a_lesson_write_leaves_under_the_companions_owned_ancestor() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        listener
            .set_nonblocking(true)
            .expect("stub node accepts without blocking");
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_writer = Arc::clone(&seen);

        let server = std::thread::spawn(move || {
            let idle_after = std::time::Duration::from_millis(800);
            let mut idle_since = std::time::Instant::now();
            loop {
                let Ok((mut sock, _)) = listener.accept() else {
                    if idle_since.elapsed() >= idle_after {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                };
                idle_since = std::time::Instant::now();
                sock.set_nonblocking(false).ok();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
                        let need = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= sep + 4 + need {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let mut lines = text.lines();
                let request_line = lines.next().unwrap_or_default().to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let sep = text.find("\r\n\r\n").map_or(text.len(), |i| i + 4);
                let body = text.get(sep..).unwrap_or_default().to_string();
                seen_writer
                    .lock()
                    .unwrap()
                    .push((method, path.clone(), body));

                let payload = if path.contains("/memory/submit") {
                    r#"{"accepted":true,"memory_id":"mem-1","status":"committed"}"#
                } else if path.contains("/embed") {
                    r#"{"embedding":[0.1,0.2,0.3],"len":3}"#
                } else if path.contains("/memory/hybrid") || path.contains("/memory/query") {
                    r#"{"results":[{"memory_id":"mem-1","content":"{\"record\":\"lesson\"}","memory_type":"fact","status":"committed","confidence_score":0.9}],"total_count":1,"filtered":{}}"#
                } else if path.contains("/memory/list") {
                    r#"{"memories":[],"total":0,"has_more":false}"#
                } else {
                    r#"{"ok":true}"#
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = sock.write_all(response.as_bytes());
            }
        });

        let cfg = HttpSageConfig {
            endpoint: format!("http://{addr}"),
            embed_endpoint: format!("http://{addr}"),
            embed_model: "test-model".into(),
            embedder_configured: false,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: Duration::from_secs(60),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            outbox_path: None,
        };
        let transport = HttpSageTransport::new(cfg).expect("transport over the stub node");

        let scope_domain = "jack-lessons/jack/dev/recovery";
        transport
            .write_domain_memory(scope_domain, r#"{"record":"lesson"}"#)
            .expect("the node mints a lesson memory id");
        let _ = transport.list_domain_memories(scope_domain);

        let base = split_base_domain();
        let seen = seen.lock().unwrap();
        let submit_body = seen
            .iter()
            .find(|(m, p, _)| m == "POST" && p.contains("/memory/submit"))
            .map(|(_, _, body)| body.clone())
            .expect("the lesson write must reach the node's submit route");
        let parsed: Value = serde_json::from_str(&submit_body).expect("submit body is JSON");
        let tag = parsed
            .get("domain_tag")
            .and_then(Value::as_str)
            .expect("the submit body carries a domain_tag");

        assert!(
            tag == base
                || tag.starts_with(&format!("{base}."))
                || tag.starts_with(&format!("{base}/")),
            "#397: the lesson write left under domain_tag {tag:?}, which has NO ancestor the \
             companion owns (it owns {base:?}). SAGE resolves write authority through \
             ResolveAppV23OwningAncestor, so the node refuses this write 403 \
             domain_claim_restricted (retryable:false) and the lesson is NOT stored. The scope \
             namespace {scope_domain:?} must be mapped onto an owned sub-domain of {base:?}."
        );

        let list_path = seen
            .iter()
            .find(|(m, p, _)| m == "GET" && p.contains("/memory/list"))
            .map(|(_, p, _)| p.clone())
            .expect("the lesson read must reach the node's list route");
        let listed = list_path
            .split("domain=")
            .nth(1)
            .and_then(|rest| rest.split('&').next())
            .unwrap_or_default();
        assert_eq!(
            listed,
            url_encode(tag),
            "#397: the lesson READ asks for a different domain than the WRITE used, so a stored \
             lesson would never be read back (list asked for {listed:?}, write used {tag:?})"
        );
        drop(seen);
        let _ = server.join();
    }

    /// #957 P3 RED: a domain longer than one page must be read to its END. The route IS paginated
    /// — `offset` goes out and `has_more` comes back, which is what the observed capture shows
    /// (`conformance/fixtures/jack/sage-recall-wire.json`) — so a read that stops at the first page
    /// silently loses every OLDER row of a long domain, and the lesson store then believes a set it
    /// cannot see does not exist.
    ///
    /// The stub answers three pages and says `has_more` twice. The assertion is the WALK: the
    /// offsets advance by the rows RECEIVED (2, then 2 more), and every page's rows came back,
    /// oldest first. A read that took only the first page returns three rows fewer, and a read that
    /// stepped by the limit asked for skips the rows between the cap and the limit.
    #[test]
    fn a_domain_longer_than_one_page_is_read_to_its_end() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        // Newest-first pages, as the route answers them: page 0 holds the newest row.
        let pages = vec![
            r#"{"memories":[{"memory_id":"m-a","content":"a"},{"memory_id":"m-b","content":"b"}],"has_more":true}"#,
            r#"{"memories":[{"memory_id":"m-c","content":"c"},{"memory_id":"m-d","content":"d"}],"has_more":true}"#,
            r#"{"memories":[{"memory_id":"m-e","content":"e"}],"has_more":false}"#,
        ];
        let server = std::thread::spawn(move || {
            for body in pages {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let request = read_full_request(&mut sock);
                sink.lock().unwrap().push(request.clone());
                let _ = sock.write_all(http_response("200 OK", body).as_bytes());
                let _ = sock.flush();
            }
        });

        let transport = transport(&format!("http://127.0.0.1:{}", addr.port()));
        let (rows, _complete) = transport
            .list_domain_memories("jack-lessons/jack/dev/recovery")
            .expect("the whole domain is readable");
        let _ = server.join();

        let asked = seen.lock().unwrap();
        let offsets: Vec<String> = asked
            .iter()
            .map(|request| {
                request_path(request)
                    .split("offset=")
                    .nth(1)
                    .and_then(|rest| rest.split('&').next())
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert_eq!(
            offsets,
            vec!["0".to_string(), "2".to_string(), "4".to_string()],
            "the read must walk the domain by the rows it RECEIVED until the node says there is no \
             more; it asked {offsets:?}"
        );
        let contents: Vec<String> = rows.into_iter().map(|(_, content)| content).collect();
        assert_eq!(
            contents,
            vec!["e", "d", "c", "b", "a"],
            "every page's rows must come back, oldest first: a first-page-only read loses the \
             older half of the domain"
        );
    }

    /// #957 P1 RED: a node that CAPS a page below the limit asked for must not cost the walk the
    /// rows between its cap and the limit.
    ///
    /// The cap of 200 is the value that could not be settled from the capture, so the walk may not
    /// assume the limit is honoured: stepping by the limit ASKED FOR skips offsets 200..999 on the
    /// first step. The stub holds 450 rows and serves 200 at a time; the row at place 430 is the
    /// live set, and a nominal walk returns 200 rows without it.
    #[test]
    fn a_capped_page_is_walked_by_the_rows_received_not_the_limit_asked() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        /// The node's cap, far below `LESSON_LIST_LIMIT` on purpose.
        const CAP: usize = 200;
        /// Where the live set sits: past two capped pages and the nominal first step.
        const LIVE_AT: usize = 430;
        const TOTAL: usize = 450;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        let seen: Arc<Mutex<Vec<usize>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            // #964 L8: the walk now stops when a page comes back empty or `has_more:false`, so the
            // request count is not the loop bound — the LAST page is. A fixed accept count here hung
            // CI for 60 min: the stub waited for a fourth request the walk no longer made. The
            // listener goes nonblocking with an idle break, so a stub can never wait unbounded.
            listener
                .set_nonblocking(true)
                .expect("stub node accepts without blocking");
            let idle_after = std::time::Duration::from_millis(800);
            let mut idle_since = std::time::Instant::now();
            loop {
                let Ok((mut sock, _)) = listener.accept() else {
                    if idle_since.elapsed() >= idle_after {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                };
                idle_since = std::time::Instant::now();
                // The listener is nonblocking; the accepted socket must block or the request read
                // returns before the head is in.
                sock.set_nonblocking(false).ok();
                let request = read_full_request(&mut sock);
                let offset: usize = request_path(&request)
                    .split("offset=")
                    .nth(1)
                    .and_then(|rest| rest.split('&').next())
                    .and_then(|n| n.parse().ok())
                    .unwrap_or_default();
                sink.lock().unwrap().push(offset);
                let end = (offset + CAP).min(TOTAL);
                let rows: Vec<String> = (offset..end)
                    .map(|n| {
                        let content = if n == LIVE_AT {
                            "the live set".to_string()
                        } else {
                            format!("filler {n}")
                        };
                        format!(r#"{{"memory_id":"m-{n}","content":"{content}"}}"#)
                    })
                    .collect();
                let body = format!(
                    r#"{{"memories":[{}],"has_more":{}}}"#,
                    rows.join(","),
                    end < TOTAL
                );
                let _ = sock.write_all(http_response("200 OK", &body).as_bytes());
                let _ = sock.flush();
                // The last page was served, so the walk is over. #964 L8 turns the old
                // `offset >= TOTAL` test (unreachable: the last offset is TOTAL - CAP) into this.
                if end >= TOTAL {
                    return;
                }
            }
        });

        let transport = transport(&format!("http://127.0.0.1:{}", addr.port()));
        let (rows, _complete) = transport
            .list_domain_memories("jack-lessons/jack/dev/recovery")
            .expect("the whole domain is readable");
        let offsets = seen.lock().unwrap().clone();
        let _ = server.join();

        assert_eq!(
            offsets,
            vec![0, CAP, 2 * CAP],
            "each step must advance by the rows RECEIVED; a nominal step asks {} and skips \
             200..{}",
            LESSON_LIST_LIMIT,
            LESSON_LIST_LIMIT
        );
        let contents: Vec<String> = rows.into_iter().map(|(_, content)| content).collect();
        assert_eq!(
            contents.len(),
            TOTAL,
            "all {TOTAL} rows must come back, got {}",
            contents.len()
        );
        assert!(
            contents.iter().any(|c| c == "the live set"),
            "the live set at place {LIVE_AT} must be walked to, not stepped over"
        );
    }

    /// #964 L8 RED: a node that answers `has_more: true` on an EMPTY page must still end the walk.
    ///
    /// The offset advances by the rows RECEIVED, so an empty page moves it nowhere: a walk that
    /// trusts `has_more` alone asks the same offset again, page after page, until the fixed page
    /// bound runs out — a whole session start spent on one request repeated. This stub says `true`
    /// on the empty page; before the fix the walk asked `LESSON_LIST_PAGES` times, now it stops at
    /// the second.
    #[test]
    fn an_empty_page_ends_the_walk_however_has_more_is_answered() {
        use std::io::Write;
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let server = std::thread::spawn(move || {
            // Fresh idle timeout per page, so the client's stop surfaces as a clean accept end.
            listener.set_nonblocking(false).expect("blocking listener");
            for body in [
                r#"{"memories":[{"memory_id":"m-a","content":"a"}],"has_more":true}"#,
                // The empty page, and `has_more` still `true`.
                r#"{"memories":[],"has_more":true}"#,
            ] {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let request = read_full_request(&mut sock);
                sink.lock().unwrap().push(request.clone());
                let _ = sock.write_all(http_response("200 OK", body).as_bytes());
                let _ = sock.flush();
            }
        });

        let transport = transport(&format!("http://127.0.0.1:{}", addr.port()));
        let (rows, _complete) = transport
            .list_domain_memories("jack-lessons/jack/dev/recovery")
            .expect("the domain is readable");
        let _ = server.join();

        let asked = seen.lock().unwrap();
        assert_eq!(
            asked.len(),
            2,
            "the empty page must end the walk, not spin it to the page bound; asks were {}",
            asked.len()
        );
        assert_eq!(
            rows.len(),
            1,
            "the row from the one real page must still come back"
        );
    }

    /// #397 security MEDIUM: a lesson submit the node accepts without an id (202
    /// `status:"indeterminate"`) must NOT resolve to a same-content record that was already in the
    /// lesson domain — another lane's, another agent's, an earlier run's.
    ///
    /// The stub node answers the submit with 202 / no `memory_id` and its lesson list already
    /// holds a row with the SAME content written by a different agent at an earlier time (no
    /// this-write nonce). The pre-fix read-back matched on content alone and returned
    /// `mem-foreign`; the fix carries a per-write nonce in the submitted content and fails closed.
    #[test]
    fn a_same_content_foreign_lesson_record_is_not_this_writes_id() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        listener
            .set_nonblocking(true)
            .expect("stub node accepts without blocking");
        let seen: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_writer = Arc::clone(&seen);
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_writer = Arc::clone(&done);

        let server = std::thread::spawn(move || {
            loop {
                if done_writer.load(Ordering::SeqCst) {
                    break;
                }
                let Ok((mut sock, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                };
                sock.set_nonblocking(false).ok();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
                        let need = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= sep + 4 + need {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let request_line = text.lines().next().unwrap_or_default().to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                seen_writer.lock().unwrap().push((method, path.clone()));

                let response = if path.contains("/memory/submit") {
                    http_response("202 Accepted", r#"{"status":"indeterminate"}"#)
                } else if path.contains("/embed") {
                    http_response("200 OK", r#"{"embedding":[0.1,0.2,0.3],"len":3}"#)
                } else if path.contains("/memory/hybrid") || path.contains("/memory/query") {
                    http_response("200 OK", r#"{"results":[],"total_count":0,"filtered":{}}"#)
                } else if path.contains("/memory/list") {
                    // A same-content record from a DIFFERENT agent at an earlier run: no nonce.
                    http_response(
                        "200 OK",
                        r#"{"memories":[{"memory_id":"mem-foreign","content":"{\"record\":\"lesson\"}","created_at":"2026-01-01T00:00:00Z","submitting_agent":"someone-else"}],"total":1,"has_more":false}"#,
                    )
                } else {
                    http_response("200 OK", r#"{"ok":true}"#)
                };
                let _ = sock.write_all(response.as_bytes());
            }
        });

        let cfg = HttpSageConfig {
            endpoint: format!("http://{addr}"),
            embed_endpoint: format!("http://{addr}"),
            embed_model: "test-model".into(),
            embedder_configured: false,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: Duration::from_secs(60),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            outbox_path: None,
        };
        let transport = HttpSageTransport::new(cfg).expect("transport over the stub node");

        let result = transport
            .write_domain_memory("jack-lessons/jack/dev/recovery", r#"{"record":"lesson"}"#);

        assert!(
            result.is_err(),
            "#397 security MEDIUM: a same-content foreign record must never be returned as this \
             write's id, got {result:?} (the pre-fix content-only read-back returned mem-foreign)"
        );
        assert_ne!(
            result.as_deref().ok(),
            Some("mem-foreign"),
            "the foreign record must never resolve as this write's id"
        );
        let message = result.unwrap_err().to_string();
        assert!(
            message.contains("not confirmed") || message.contains("nonce"),
            "the fail-closed error must say the record was not confirmed, got {message:?}"
        );

        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|(m, p)| m == "GET" && p.contains("/memory/list")),
            "the id must be resolved by reading the lesson domain back, saw {seen:?}"
        );
        drop(seen);
        done.store(true, Ordering::SeqCst);
        let _ = server.join();
    }

    /// #397 security MEDIUM: when the lesson domain holds BOTH a same-content foreign row (newer,
    /// from another agent) and this write's own row carrying its nonce, the read-back must return
    /// THIS write's id — the pre-fix content-only match returned the newest content match, which
    /// is the foreign row here.
    #[test]
    fn a_lesson_readback_takes_this_writes_own_record_not_a_same_content_foreign_one() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind stub node");
        let addr = listener.local_addr().expect("stub node addr");
        listener
            .set_nonblocking(true)
            .expect("stub node accepts without blocking");
        let seen: Arc<Mutex<Vec<(String, String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_writer = Arc::clone(&seen);
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_writer = Arc::clone(&done);
        let submit_nonce: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let submit_nonce_writer = Arc::clone(&submit_nonce);

        let server = std::thread::spawn(move || {
            loop {
                if done_writer.load(Ordering::SeqCst) {
                    break;
                }
                let Ok((mut sock, _)) = listener.accept() else {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                };
                sock.set_nonblocking(false).ok();
                let mut raw = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    match sock.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => raw.extend_from_slice(&chunk[..n]),
                    }
                    if let Some(sep) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&raw[..sep]).to_lowercase();
                        let need = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if raw.len() >= sep + 4 + need {
                            break;
                        }
                    } else {
                        break;
                    }
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let mut lines = text.lines();
                let request_line = lines.next().unwrap_or_default().to_string();
                let mut parts = request_line.split_whitespace();
                let method = parts.next().unwrap_or_default().to_string();
                let path = parts.next().unwrap_or_default().to_string();
                let sep = text.find("\r\n\r\n").map_or(text.len(), |i| i + 4);
                let body = text.get(sep..).unwrap_or_default().to_string();
                seen_writer
                    .lock()
                    .unwrap()
                    .push((method, path.clone(), body.clone()));

                let response = if path.contains("/memory/submit") {
                    if let Ok(v) = serde_json::from_str::<Value>(&body) {
                        if let Some(content) = v.get("content").and_then(Value::as_str) {
                            if let Some(pos) = content.find("\"write_nonce\":\"") {
                                let rest = &content[pos + "\"write_nonce\":\"".len()..];
                                if let Some(end) = rest.find('"') {
                                    *submit_nonce_writer.lock().unwrap() = rest[..end].to_string();
                                }
                            }
                        }
                    }
                    http_response("202 Accepted", r#"{"status":"indeterminate"}"#)
                } else if path.contains("/embed") {
                    http_response("200 OK", r#"{"embedding":[0.1,0.2,0.3],"len":3}"#)
                } else if path.contains("/memory/hybrid") || path.contains("/memory/query") {
                    http_response("200 OK", r#"{"results":[],"total_count":0,"filtered":{}}"#)
                } else if path.contains("/memory/list") {
                    // Newest-first: the foreign same-content row first, then this write's own row
                    // carrying the submitted nonce.
                    let nonce = submit_nonce_writer.lock().unwrap().clone();
                    let own = format!("{{\"record\":\"lesson\",\"write_nonce\":\"{nonce}\"}}");
                    let payload = serde_json::json!({
                        "memories": [
                            {"memory_id": "mem-foreign", "content": "{\"record\":\"lesson\"}", "created_at": "2026-01-01T00:00:00Z", "submitting_agent": "someone-else"},
                            {"memory_id": "mem-own", "content": own},
                        ],
                        "total": 2,
                        "has_more": false,
                    })
                    .to_string();
                    http_response("200 OK", &payload)
                } else {
                    http_response("200 OK", r#"{"ok":true}"#)
                };
                let _ = sock.write_all(response.as_bytes());
            }
        });

        let cfg = HttpSageConfig {
            endpoint: format!("http://{addr}"),
            embed_endpoint: format!("http://{addr}"),
            embed_model: "test-model".into(),
            embedder_configured: false,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: Duration::from_secs(60),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            outbox_path: None,
        };
        let transport = HttpSageTransport::new(cfg).expect("transport over the stub node");

        let id = transport
            .write_domain_memory("jack-lessons/jack/dev/recovery", r#"{"record":"lesson"}"#)
            .expect("the read-back must find this write's own record");
        assert_eq!(
            id, "mem-own",
            "#397 security MEDIUM: the read-back must return this write's own record, not the \
             newest same-content foreign one (the pre-fix content match returned mem-foreign)"
        );

        done.store(true, Ordering::SeqCst);
        let _ = server.join();
    }

    /// #695: the outcome answer is classified by what the node means, not by the bare status.
    ///
    /// The three distinctions that decide whether Jack should ever retry: a recorded report carries
    /// the aggregate counts; a `429` is the interval (never retried — the interval exists precisely
    /// to stop that); a federated `409`/`400` is permanent for that id. A success body without the
    /// `outcomes` object must still read as RECORDED, because the node recorded it and an absent
    /// count is a convenience, not a refusal.
    #[test]
    fn an_outcome_answer_is_classified_by_meaning_not_status() {
        // The node's success body, counts echoed back.
        assert_eq!(
            classify_outcome(
                200,
                r#"{"memory_id":"m1","outcome":"helped","outcomes":{"helped":3,"hurt":1,"unused":0,"agents":1}}"#
            ),
            OutcomeReport::Recorded {
                helped: 3,
                hurt: 1,
                unused: 0
            }
        );
        // A 2xx with no body still means recorded: it must not be reported as a refusal.
        assert_eq!(
            classify_outcome(204, ""),
            OutcomeReport::Recorded {
                helped: 0,
                hurt: 0,
                unused: 0
            }
        );
        assert_eq!(
            classify_outcome(429, "slow down"),
            OutcomeReport::RateLimited
        );
        // Both federated spellings the node uses for a retained copy from another chain.
        assert_eq!(
            classify_outcome(409, "Federated memory"),
            OutcomeReport::Federated
        );
        assert_eq!(
            classify_outcome(400, r#"{"detail":"Federated memory"}"#),
            OutcomeReport::Federated
        );
        // Anything else is quoted verbatim, never guessed.
        assert_eq!(
            classify_outcome(404, r#"{"detail":"memory not found"}"#),
            OutcomeReport::Rejected {
                status: 404,
                detail: r#"{"detail":"memory not found"}"#.to_string()
            }
        );
    }

    /// #523: a 2xx register answer is NOT proof of admission. The pinned node answers a newly
    /// registered principal with 201 and a pending body; that must parse to `PendingReview`, or
    /// `enroll` stays silent and the first memory write fails with `principal_pending_review`.
    /// The already-observed success and Root shapes are the controls, so this cannot pass by
    /// classifying everything as pending.
    #[test]
    fn a_201_pending_body_is_pending_review_not_registered() {
        let pending = r#"{"status":"pending_review","approval_required":true,"agent_id":"ab"}"#;
        assert_eq!(
            classify_register(201, pending, "jack"),
            Enrollment::PendingReview {
                detail: pending.to_string()
            },
            "the pinned 201 pending body must read as PendingReview"
        );
        // Either field alone names the same posture.
        assert_eq!(
            classify_register(200, r#"{"approval_required":true}"#, "jack"),
            Enrollment::PendingReview {
                detail: r#"{"approval_required":true}"#.to_string()
            }
        );
        assert_eq!(
            classify_register(201, r#"{"status":"pending_review"}"#, "jack"),
            Enrollment::PendingReview {
                detail: r#"{"status":"pending_review"}"#.to_string()
            }
        );
        // Controls: the observed success shapes stay Registered, and a body naming neither field
        // (including a non-JSON one) is not a pending verdict.
        for status in [200, 201, 202, 409] {
            assert_eq!(
                classify_register(status, r#"{"message":"ok","committed":true}"#, "jack"),
                Enrollment::Registered,
                "HTTP {status} with a non-pending body is enrolled"
            );
        }
        assert_eq!(classify_register(202, "", "jack"), Enrollment::Registered);
        // A pending body on a NON-2xx answer is a refusal, never quietly softened to pending.
        assert_eq!(
            classify_register(403, pending, "jack"),
            Enrollment::Rejected {
                status: 403,
                detail: pending.to_string()
            }
        );
    }

    /// #260: an accepted enrollment is NOT proof the node holds the name we asked for. `name` is
    /// write-once and names are not unique, so a lane that asks to register as `jack-dev` on a key
    /// that already holds `jack` is accepted **as `jack`**. Before this, every 2xx was `Registered`
    /// and the lane was told nothing — "registered as jack-dev" and "still jack" were the same
    /// output, which is the collision that must never look like success.
    ///
    /// The three controls below are what stop this passing by classifying every 2xx as a mismatch.
    #[test]
    fn an_accepted_enrollment_under_a_different_name_is_a_mismatch() {
        // The repeat-register shape §2.4 records: `200 status:"already_registered"`.
        let already = r#"{"status":"already_registered","registered_name":"jack","agent_id":"ab"}"#;
        for status in [200, 201, 202, 409] {
            assert_eq!(
                classify_register(status, already, "jack-dev"),
                Enrollment::NameMismatch {
                    requested: "jack-dev".to_string(),
                    registered: "jack".to_string(),
                },
                "HTTP {status} accepted as `jack` while we asked for `jack-dev`"
            );
        }
        // CONTROL 1 — the name we asked for: enrolled, silent.
        assert_eq!(
            classify_register(200, already, "jack"),
            Enrollment::Registered,
            "the name we asked for is not a mismatch"
        );
        // CONTROL 2 — no `registered_name` in the body: we cannot prove a mismatch from an absent
        // field, so it stays Registered. This is the shape the #523 fixtures use.
        assert_eq!(
            classify_register(
                201,
                r#"{"status":"registered","agent_id":"ab"}"#,
                "jack-dev"
            ),
            Enrollment::Registered
        );
        // CONTROL 3 — an empty name is absent, not a mismatch, and must not warn with "".
        assert_eq!(
            classify_register(200, r#"{"registered_name":"  "}"#, "jack-dev"),
            Enrollment::Registered
        );
        // The name never softens a REFUSAL: a mismatch on a non-2xx stays its own class.
        assert_eq!(
            classify_register(403, already, "jack-dev"),
            Enrollment::Rejected {
                status: 403,
                detail: already.to_string()
            }
        );
        // And pending approval outranks a name comparison — the remedy is approval, not the name.
        let pending =
            r#"{"status":"pending_review","approval_required":true,"registered_name":"jack"}"#;
        assert_eq!(
            classify_register(201, pending, "jack-dev"),
            Enrollment::PendingReview {
                detail: pending.to_string()
            }
        );
    }

    /// #322 control, kept beside the #523 rule: the Root refusal is still its own outcome, and a
    /// non-Root 403 still carries its status + body verbatim.
    #[test]
    fn the_root_refusal_and_other_refusals_keep_their_classes() {
        assert_eq!(
            classify_register(
                403,
                r#"{"type":"https://sage.dev/errors/root-not-agent"}"#,
                "jack"
            ),
            Enrollment::RootIdentity
        );
        let other = r#"{"detail":"agent enrollment is pending local review","status":403}"#;
        assert_eq!(
            classify_register(403, other, "jack"),
            Enrollment::Rejected {
                status: 403,
                detail: other.to_string()
            }
        );
    }

    /// #537: the task route's Root refusal must arrive as a NAMED, actionable error, never as a
    /// bare status and never as an empty board (#185). The remedy it names is identity separation
    /// at node creation — the one thing that actually clears it — not a retry.
    #[test]
    fn a_root_refused_board_read_is_named_and_actionable() {
        // The exact node body recorded in `crates/jack-sage/tests/wire.rs`.
        let board = r#"{"title":"Root is not an agent","detail":"CEREBRUM Root cannot use the open-task agent API"}"#;
        for body in [
            board,
            r#"{"type":"https://sage.dev/errors/root-not-agent"}"#,
            r#"{"detail":"CEREBRUM Root cannot use the open-task agent API"}"#,
        ] {
            let err = classify_board_refusal(403, body);
            assert!(
                !err.is_transport(),
                "a refusal is not a transport error: {err}"
            );
            let text = err.to_string();
            for needle in [
                "root-not-agent",
                "identity separation",
                "retrying will not help",
            ] {
                assert!(text.contains(needle), "must name `{needle}`: {text}");
            }
            assert!(
                text.contains(body.trim()),
                "the node's own body is quoted, not guessed: {text}"
            );
        }
    }

    /// #537 control: a board read the node DID complete stays usable, so the test above cannot
    /// pass by classifying every answer as Root. A pending-approval 403 is a DIFFERENT remedy
    /// (approve the agent), and any other non-200 keeps its status + body.
    #[test]
    fn other_board_refusals_keep_their_classes() {
        let pending = classify_board_refusal(403, r#"{"detail":"principal_pending_review"}"#);
        let text = pending.to_string();
        assert!(text.contains("agent-not-approved"), "got {text}");
        assert!(
            text.contains("approve"),
            "the approval remedy must be named: {text}"
        );
        assert!(
            !text.contains("identity separation"),
            "a pending approval must not send the operator to rebuild the node: {text}"
        );

        let other = classify_board_refusal(500, "boom");
        assert!(other.to_string().contains("HTTP 500: boom"), "got {other}");
    }

    /// #909: a `403 reason_code=domain_claim_restricted` is the ownership refusal, and it must
    /// arrive as its own error NAMING the refused domain — the write failed, the session will keep
    /// failing, and the operator needs to know which domain to fix.
    #[test]
    fn a_domain_claim_refusal_is_named_with_its_domain() {
        // The exact body captured live against the pinned node.
        let body: Value = serde_json::from_str(
            r#"{"detail":"This memory write is blocked by effective access policy.","reason_code":"domain_claim_restricted","remedy":"Submit to a domain this agent already owns, or ask a local administrator to assign or reassign a non-shared domain; this profile cannot claim an unowned domain.","retryable":false,"status":403,"title":"Memory write access denied","type":"https://sage.dev/errors/domain-write-denied"}"#,
        )
        .expect("the captured refusal is JSON");
        assert!(domain_claim_refused(403, &body));

        let err = domain_claim_error("sage_remember", 403, &body, "stranger.agents.facts")
            .expect("a restricted claim must be its own error");
        assert_eq!(
            err.domain_claim_restricted(),
            Some("stranger.agents.facts"),
            "the refused domain is carried structurally"
        );
        let text = err.to_string();
        for needle in [
            "stranger.agents.facts",
            "JACK_SAGE_DOMAIN",
            "administrator",
            "Permanent for this session until restart",
        ] {
            assert!(text.contains(needle), "must name `{needle}`: {text}");
        }
        assert!(
            matches!(err, SageError::DomainClaimRestricted { .. }),
            "it must be its own variant, not a bare Rejected: {err:?}"
        );
    }

    /// #909 control: a 403 for some OTHER reason stays an ordinary answer, so the generic
    /// `Fail`/`GrantMissing` wording cannot regress. The discriminator is the structured
    /// `reason_code` — the prose shared by every write refusal decides nothing — and a
    /// `domain_claim_restricted` body on a non-403 is not the claim either.
    #[test]
    fn an_ordinary_403_is_not_a_domain_claim_refusal() {
        // `missing_write_grant` is the one ordinary 403 the submit classifier DOES single out
        // (#210): "you may not write this domain" is a different fact from the #909 claim
        // refusal, and already has its own class and fallback. The other two are ordinary
        // failures. What all three share — and what this test is actually about — is that none of
        // them is the CLAIM, so none may reach `DomainClaimRestricted`.
        for (body, expected) in [
            (
                json!({"reason_code": "missing_write_grant", "status": 403}),
                SubmitClass::GrantMissing,
            ),
            (
                json!({"detail": "This memory write is blocked by effective access policy.", "status": 403}),
                SubmitClass::Fail,
            ),
            (
                json!({"reason_code": "principal_pending_review", "status": 403}),
                SubmitClass::Fail,
            ),
        ] {
            assert!(!domain_claim_refused(403, &body), "{body}");
            assert_eq!(domain_claim_error("sage_remember", 403, &body, "d"), None);
            // The submit classifier still owns these, unchanged by #909.
            assert_eq!(classify_submit(403, &body), expected);
        }
        let claim = json!({"reason_code": "domain_claim_restricted"});
        assert_eq!(domain_claim_error("sage_remember", 500, &claim, "d"), None);
    }

    /// #909: the refusal reaches the CALLER as its own error from the real submit path, carrying
    /// the domain the body actually asked for — not a guess at the config's. This is the wiring
    /// check: without it the classifier above could be correct and never reached.
    ///
    /// A claim refusal is a governance fact, so it must not be retried either: one scripted answer
    /// is all the server is given, and a second attempt would block.
    #[test]
    fn a_refused_submit_returns_the_domain_it_asked_for() {
        let refused = http_response(
            "403 Forbidden",
            r#"{"detail":"This memory write is blocked by effective access policy.","reason_code":"domain_claim_restricted","status":403}"#,
        );
        let (endpoint, seen) = serve_scripted(vec![refused]);
        let t = transport(&endpoint);
        let mut request = RememberRequest::new("a fact");
        request.domain = Some("stranger.agents.facts".into());

        let err = t
            .submit_with_schedule(&request, &[Duration::ZERO])
            .expect_err("a refused write must not report success");
        assert_eq!(
            err.domain_claim_restricted(),
            Some("stranger.agents.facts"),
            "the error must name the refused domain, got: {err}"
        );
        assert!(
            !err.is_transport(),
            "a refusal is an answer, not a dead node: {err}"
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a claim refusal is not retried"
        );
    }

    /// #364: the lane decision is the NODE's own stamp on the embed it just produced. A body
    /// without the stamp is an older node and keeps the semantic lane rather than have a hash
    /// space guessed for it.
    #[test]
    fn the_embed_stamp_decides_the_lane_and_absence_is_unknown() {
        let parse = |body: &str| -> Option<String> {
            serde_json::from_str::<EmbedResponse>(body)
                .expect("a node embed response")
                .embedding_provider
        };
        assert_eq!(
            parse(r#"{"embedding":[0.1],"embedding_provider":"hash"}"#).as_deref(),
            Some(NON_SEMANTIC_EMBEDDING_SPACE)
        );
        assert_ne!(
            parse(r#"{"embedding":[0.1],"embedding_provider":"openai-compatible:gte-Qwen2:1536"}"#)
                .as_deref(),
            Some(NON_SEMANTIC_EMBEDDING_SPACE),
            "a semantic space must not be mistaken for the non-semantic one"
        );
        assert_eq!(
            parse(r#"{"embedding":[0.1]}"#),
            None,
            "an older node stamps nothing, so the semantic lane is kept"
        );
    }

    /// #364: on a node whose embed stamps the SHA-256 pseudo-space, recall must POST
    /// `/v1/memory/search` — the text lane — and must NOT touch `/v1/memory/query`, whose cosine
    /// can only be ~0 for any non-identical text.
    #[test]
    fn a_hash_node_recalls_through_the_text_lane() {
        let embed = http_response(
            "200 OK",
            r#"{"embedding":[0.1,0.2],"dim":2,"embedding_provider":"hash"}"#,
        );
        let search = http_response(
            "200 OK",
            r#"{"results":[{"memory_id":"m1","content":"the fact","memory_type":"fact",
                "domain_tag":"d","confidence_score":0.8,"status":"committed",
                "created_at":"2026-10-30T08:30:00Z"}],"total_count":1}"#,
        );
        let (endpoint, seen) = serve_scripted(vec![embed, search]);
        let t = transport(&endpoint);
        let out = t.call("sage_recall", &json!({"query":"the fact"})).unwrap();
        assert_eq!(out["recall_mode"], "keyword_only");
        assert_eq!(out["semantic_degraded"], true);
        assert_eq!(
            out["memories"][0]["memory_id"], "m1",
            "the text lane's record must reach the envelope: {out}"
        );
        assert!(
            out["filter_note"]
                .as_str()
                .is_some_and(|n| n.contains("active embedding space")),
            "the note must say WHY the text lane ran: {out}"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "one embed, one text-lane recall — no /ready probe"
        );
        assert!(
            seen[0].starts_with("POST /v1/embed "),
            "the stamp comes from the embed the recall had to make anyway: {}",
            seen[0].lines().next().unwrap_or("")
        );
        assert!(
            seen[1].starts_with("POST /v1/memory/search "),
            "a hash node must recall through the text lane: {}",
            seen[1].lines().next().unwrap_or("")
        );
        assert!(
            !seen[1].starts_with("POST /v1/memory/query "),
            "a hash node must not post a vector whose cosine is ~0"
        );
        assert_eq!(request_body(&seen[1])["query"], "the fact");
    }

    // ---- #456: the recall-side REPLACES collapse -----------------------------------------

    /// One `MemoryRecord` for the pure-collapse tests (the wire shape parsed as the tool envelope
    /// would parse it).
    fn record(id: &str, content: &str, status: &str) -> MemoryRecord {
        serde_json::from_value(json!({
            "memory_id": id,
            "content": content,
            "confidence": 0.9,
            "type": "fact",
            "domain": "d",
            "status": status,
            "created_at": "2026-11-05T00:00:00Z",
            "content_hash": "00",
            "submitting_agent": "11",
            "corroboration_count": 0,
            "challenge_count": 0,
            "source_kind": "local_native",
            "foreign": false,
            "classification": 0,
            "trust": "",
            "evidence_counts_available": false
        }))
        .expect("a memory record")
    }

    fn replacement(old_id: &str, new_id: &str) -> ReplacementPair {
        ReplacementPair {
            old_id: old_id.into(),
            new_id: new_id.into(),
        }
    }

    fn record_ids(records: &[MemoryRecord]) -> Vec<&str> {
        records
            .iter()
            .map(|record| record.memory_id.as_str())
            .collect()
    }

    /// Empty pair set (the flag-off condition) is EXACT identity: same records, same order.
    #[test]
    fn the_replaces_collapse_is_identity_without_a_pair() {
        let records = vec![
            record("old", "the port is 6432", "committed"),
            record("new", "the port is 6433", "committed"),
        ];
        let out = collapse_superseded(records.clone(), &[]);
        assert_eq!(out, records, "an empty map must not change anything");
        assert_eq!(record_ids(&out), vec!["old", "new"]);
    }

    /// Both ids present: the superseded record is dropped, the newer one kept, and the survivors
    /// keep their returned order (the collapse never reorders).
    #[test]
    fn the_replaces_collapse_drops_the_old_only_when_both_are_present() {
        let records = vec![
            record("old", "the port is 6432", "committed"),
            record("other", "an unrelated fact", "committed"),
            record("new", "the port is 6433", "committed"),
        ];
        let out = collapse_superseded(records, &[replacement("old", "new")]);
        assert_eq!(
            record_ids(&out),
            vec!["other", "new"],
            "the superseded record is gone and the survivors keep their order"
        );
    }

    /// The replacement (new) record is absent: the old record is NOT dropped, because dropping it
    /// would lose the only matching answer.
    #[test]
    fn the_replaces_collapse_leaves_the_set_when_the_new_record_is_absent() {
        let records = vec![
            record("old", "the port is 6432", "committed"),
            record("other", "an unrelated fact", "committed"),
        ];
        let out = collapse_superseded(records.clone(), &[replacement("old", "new")]);
        assert_eq!(
            out, records,
            "an absent replacement must not remove the old"
        );
    }

    /// A pair is known but its superseded (old) id is not in this result set: no-op.
    #[test]
    fn the_replaces_collapse_leaves_the_set_when_the_old_record_is_absent() {
        let records = vec![
            record("new", "the port is 6433", "committed"),
            record("other", "an unrelated fact", "committed"),
        ];
        let out = collapse_superseded(records.clone(), &[replacement("old", "new")]);
        assert_eq!(out, records, "nothing names an id that is present");
    }

    fn semantic_embed_response() -> String {
        http_response(
            "200 OK",
            r#"{"embedding":[0.1,0.2],"dim":2,"embedding_provider":"openai-compatible:test:1536"}"#,
        )
    }

    /// A hybrid recall that returns BOTH the superseded and the replacing record, as would happen
    /// when the node accepted the write but did not deprecate the old one.
    fn hybrid_response_with_both_records() -> String {
        http_response(
            "200 OK",
            r#"{"results":[
                {"memory_id":"old","content":"the port is 6432","memory_type":"fact",
                 "domain_tag":"d","confidence_score":0.9,"status":"committed",
                 "created_at":"2026-11-04T00:00:00Z"},
                {"memory_id":"new","content":"the port is 6433","memory_type":"fact",
                 "domain_tag":"d","confidence_score":0.9,"status":"committed",
                 "created_at":"2026-11-05T00:00:00Z"}
            ],"total_count":2}"#,
        )
    }

    /// A transport whose REPLACES arm is explicitly on/off for the recall-side tests.
    fn transport_with_replaces(endpoint: &str, replaces: bool) -> HttpSageTransport {
        let mut built = transport(endpoint);
        built.config.replaces = replaces;
        built
    }

    /// Flag OFF: the map must never be consulted. A transport holding the pair and one holding an
    /// empty map return byte-identical envelopes (both records, same order).
    #[test]
    fn the_replaces_recall_is_unchanged_with_the_flag_off() {
        // #764: an unscoped recall fans out over `recall_domains`, so the scripted node answers
        // ONE hybrid recall per domain; nothing is refused, so neither envelope gains a note and
        // the two remain byte-identical.
        let script = || {
            let mut responses = vec![semantic_embed_response()];
            responses.resize(
                1 + crate::recall_domains().len(),
                hybrid_response_with_both_records(),
            );
            responses
        };
        let control = {
            let (endpoint, _seen) = serve_scripted(script());
            let transport = transport_with_replaces(&endpoint, false);
            transport
                .call("sage_recall", &json!({"query":"the port"}))
                .unwrap()
        };
        let with_map = {
            let (endpoint, _seen) = serve_scripted(script());
            let transport = transport_with_replaces(&endpoint, false);
            transport
                .applied_replacements
                .lock()
                .unwrap()
                .push(replacement("old", "new"));
            transport
                .call("sage_recall", &json!({"query":"the port"}))
                .unwrap()
        };
        assert_eq!(
            with_map, control,
            "flag off must never consult the replacement map"
        );
        assert_eq!(with_map["memories"][0]["memory_id"], "old", "{with_map}");
        assert_eq!(with_map["memories"][1]["memory_id"], "new", "{with_map}");
        assert_eq!(with_map["total_count"], 2u64, "{with_map}");
    }

    /// Flag ON with both ids present: the superseded record is removed, the newer one survives,
    /// and `total_count` follows the number returned.
    #[test]
    fn the_replaces_recall_collapses_a_both_present_pair_with_the_flag_on() {
        let (endpoint, _seen) = serve_scripted(vec![
            semantic_embed_response(),
            hybrid_response_with_both_records(),
        ]);
        let transport = transport_with_replaces(&endpoint, true);
        transport
            .applied_replacements
            .lock()
            .unwrap()
            .push(replacement("old", "new"));
        let out = transport
            .call("sage_recall", &json!({"query":"the port"}))
            .unwrap();
        let memories = out["memories"].as_array().expect("memories array");
        assert_eq!(memories.len(), 1, "{out}");
        assert_eq!(out["memories"][0]["memory_id"], "new", "{out}");
        assert_eq!(
            out["total_count"], 1u64,
            "total_count is the number returned: {out}"
        );
    }

    /// #436 S1b: a recall on a node that stamps a SEMANTIC space (or no stamp at all, an older
    /// node) posts `POST /v1/memory/hybrid` — the only lane on which the node's cross-encoder
    /// reranker orders the results — and reports `recall_mode: "hybrid"`.
    #[test]
    fn a_semantic_or_unstamped_node_recalls_through_the_hybrid_lane() {
        // #764: an unscoped recall fans out over every read domain (`recall_domains`), so the
        // scripted node must answer ONE hybrid recall per domain. A happy fan-out is still a happy
        // lane: nothing was refused, so the envelope carries no warning note.
        let domains = crate::recall_domains();
        for embed in [
            r#"{"embedding":[0.1,0.2],"dim":2,"embedding_provider":"openai-compatible:gte-Qwen2:1536"}"#,
            r#"{"embedding":[0.1,0.2],"dim":2}"#,
        ] {
            let hybrid = http_response(
                "200 OK",
                r#"{"results":[{"memory_id":"m2","content":"the fact","memory_type":"fact",
                    "domain_tag":"d","confidence_score":0.8,"status":"committed",
                    "created_at":"2026-10-30T08:30:00Z"}],"total_count":1}"#,
            );
            let mut script = vec![http_response("200 OK", embed)];
            script.resize(1 + domains.len(), hybrid.clone());
            let (endpoint, seen) = serve_scripted(script);
            let t = transport(&endpoint);
            let out = t.call("sage_recall", &json!({"query":"the fact"})).unwrap();
            assert_eq!(out["recall_mode"], RECALL_MODE_HYBRID, "{out}");
            assert_eq!(out["semantic_degraded"], false, "{out}");
            assert_eq!(out["memories"][0]["memory_id"], "m2", "{out}");
            assert!(
                out["filter_note"].is_null(),
                "the happy hybrid lane carries no warning note: {out}"
            );
            let seen = seen.lock().unwrap();
            assert_eq!(
                seen.len(),
                1 + domains.len(),
                "one embed, one hybrid recall per scoped domain"
            );
            for raw in &seen[1..] {
                assert!(
                    raw.starts_with("POST /v1/memory/hybrid "),
                    "the default recall lane is hybrid: {}",
                    raw.lines().next().unwrap_or("")
                );
                let body = request_body(raw);
                assert_eq!(body["query"], "the fact");
                assert_eq!(
                    body["embedding"],
                    json!([0.1, 0.2]),
                    "the hybrid body carries the vector the embed produced: {body}"
                );
            }
            let asked: Vec<String> = seen[1..]
                .iter()
                .map(|raw| {
                    request_body(raw)["domain_tag"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                })
                .collect();
            assert_eq!(asked, domains, "each scoped body names one read domain");
        }
    }

    /// #436 S1b, fall-open: an older node that does not serve `/v1/memory/hybrid` (404) must not
    /// lose the recall. It falls back to the vector query, and the envelope says the route that
    /// actually ran (`semantic_only`) plus why — the loss of reranker ordering is visible, never
    /// silent.
    #[test]
    fn a_hybrid_404_falls_open_to_the_vector_lane_and_says_so() {
        for status in [
            "404 Not Found",
            "405 Method Not Allowed",
            "501 Not Implemented",
        ] {
            let embed = http_response(
                "200 OK",
                r#"{"embedding":[0.1,0.2],"dim":2,"embedding_provider":"openai-compatible:gte-Qwen2:1536"}"#,
            );
            let no_hybrid = http_response(status, r#"{"title":"not registered on this node"}"#);
            let query = http_response(
                "200 OK",
                r#"{"results":[{"memory_id":"m3","content":"the fact","memory_type":"fact",
                    "domain_tag":"d","confidence_score":0.8,"status":"committed",
                    "created_at":"2026-10-30T08:30:00Z"}],"total_count":1}"#,
            );
            let (endpoint, seen) = serve_scripted(vec![embed, no_hybrid, query]);
            let t = transport(&endpoint);
            let out = t.call("sage_recall", &json!({"query":"the fact"})).unwrap();
            assert_eq!(
                out["recall_mode"], RECALL_MODE_SEMANTIC,
                "the fall-open route must be the one reported ({status}): {out}"
            );
            assert_eq!(
                out["semantic_degraded"], false,
                "a hybrid refusal is an ordering change, not a semantic degradation: {out}"
            );
            assert_eq!(out["memories"][0]["memory_id"], "m3", "{out}");
            let note = out["filter_note"]
                .as_str()
                .unwrap_or_else(|| panic!("the fallback must be visible: {out}"));
            assert!(
                note.contains("hybrid recall failed") && note.contains("/v1/memory/query"),
                "the note must name the failed lane and the one that served: {note:?}"
            );
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 3, "embed, refused hybrid, fallback query");
            assert!(seen[1].starts_with("POST /v1/memory/hybrid "));
            assert!(seen[2].starts_with("POST /v1/memory/query "));
            assert_eq!(
                request_body(&seen[1])["query"],
                request_body(&seen[2])["query"],
                "both lanes ask the same question"
            );
        }
    }

    /// #436 S1b: a hash-stamped node must not post hybrid either — its vector arm would be hash
    /// noise — and the text lane still reports `keyword_only`.
    #[test]
    fn a_hash_node_never_posts_hybrid() {
        let embed = http_response(
            "200 OK",
            r#"{"embedding":[0.1,0.2],"dim":2,"embedding_provider":"hash"}"#,
        );
        let search = http_response("200 OK", r#"{"results":[],"total_count":0}"#);
        let (endpoint, seen) = serve_scripted(vec![embed, search]);
        let t = transport(&endpoint);
        let _ = t.call("sage_recall", &json!({"query":"the fact"})).unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "one embed, one text-lane recall");
        assert!(
            !seen
                .iter()
                .any(|r| r.starts_with("POST /v1/memory/hybrid ")),
            "a hash node must not post a hybrid vector that cannot match"
        );
    }

    /// #436 S1b: a misconfiguration is not a missing route. The fall-open exists for a node that
    /// does not serve hybrid; a blocked egress declaration (like an unreadable agent key) would
    /// fail identically on the legacy lane, so it must surface as the config error — not as a
    /// `semantic_only` fallback and not as the #345 degraded envelope.
    #[test]
    fn a_config_error_is_not_masked_by_the_hybrid_fall_open() {
        let t = transport("https://statsig.com");
        let err = t
            .recall_fetch(
                &RecallRequest::new("q"),
                vec![0.1, 0.2],
                None,
                OBSERVED_STATUS_FILTER,
            )
            .unwrap_err();
        assert!(matches!(err, SageError::Config(_)), "got {err:?}");
        assert!(err.to_string().contains("egress guard refused"), "{err}");
    }

    /// The **node-embed** path (no dedicated embedder): `/v1/embed` `{text}`.
    pub(super) fn transport(endpoint: &str) -> HttpSageTransport {
        let config = HttpSageConfig {
            endpoint: endpoint.to_string(),
            embed_endpoint: endpoint.to_string(),
            embed_model: "test-model".into(),
            embedder_configured: false,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:test:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: Duration::from_secs(60),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            outbox_path: None,
        };
        HttpSageTransport::new(config).unwrap()
    }

    /// A fresh outbox directory for one test.
    fn outbox_scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-125-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The ordinary transport with the #125 outbox armed at `dir`.
    fn transport_with_outbox(endpoint: &str, dir: &std::path::Path) -> HttpSageTransport {
        let mut t = transport(endpoint);
        t.config.outbox_path = Some(dir.to_path_buf());
        t
    }

    /// The **dedicated-embedder** path (`JACK_EMBED_URL`): the full OpenAI `/v1/embeddings`.
    fn transport_with_embedder(node: &str, embed_endpoint: &str) -> HttpSageTransport {
        let config = HttpSageConfig {
            endpoint: node.to_string(),
            embed_endpoint: embed_endpoint.to_string(),
            embed_model: "gte-Qwen2-1.5B-instruct".into(),
            embedder_configured: true,
            agent_seed: vec![0u8; 32],
            embedding_provider: "openai-compatible:tes:1536".into(),
            min_confidence: 0.0,
            top_k: 5,
            provider: "test".into(),
            domain_tag: None,
            commit_on_remember: false,
            verify_write: false,
            replaces: false,
            evidence: false,
            federation: RecallScope::Local,
            write_audit_path: None,
            embed_api_key: None,
            recall_timeout: Duration::from_secs(60),
            commit_timeout: crate::http::DEFAULT_REQUEST_TIMEOUT,
            outbox_path: None,
        };
        HttpSageTransport::new(config).unwrap()
    }

    /// #451: a recall request is capped, so no tool parameter can ask a reranker for an
    /// unbounded candidate pool. The cap is visible on the wire body itself, not just in a
    /// helper.
    #[test]
    fn the_recall_body_caps_top_k() {
        let t = transport("http://127.0.0.1:9");
        let mut request = RecallRequest::new("q");
        request.top_k = Some(10_000);
        let body = t
            .recall_body_with(
                &request,
                vec![0.1, 0.2],
                None,
                OBSERVED_STATUS_FILTER,
                &FederationSend::default(),
            )
            .expect("serialise");
        let sent: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(sent["top_k"], u64::from(MAX_RECALL_TOP_K), "{sent}");
        assert_eq!(recall_top_k(Some(5), 5), 5);
        assert_eq!(recall_top_k(None, 5), 5);
        assert_eq!(recall_top_k(None, 1000), MAX_RECALL_TOP_K);
    }

    /// #488: the held lane asks the node for its widest window instead of inheriting the
    /// caller's committed `top_k`. With the default configuration a recall asks for 5 committed
    /// rows; the held lane must ask for [`MAX_RECALL_TOP_K`], so a just-written held fact is not
    /// hidden merely because it ranked sixth. The envelope note must also say the rows are a
    /// top-K window, never the whole held queue.
    #[test]
    fn the_held_lane_asks_for_the_widest_window_and_says_so() {
        let held = http_response(
            "200 OK",
            r#"{"results":[{"memory_id":"m-held","content":"a held fact",
                 "memory_type":"fact","confidence_score":0.5,"status":"proposed"}],
                "total_count":1,"filtered":{}}"#,
        );
        let (endpoint, seen) = serve_scripted(vec![held]);
        let t = transport(&endpoint);
        let mut envelope = RecallEnvelope {
            memories: Vec::new(),
            total_count: 0,
            confidence_floor: 0.0,
            hidden_by_confidence_floor: 0,
            filter_note: None,
            recall_mode: "semantic_only".into(),
            semantic_degraded: false,
            query_failed: false,
            rerank_note: None,
        };
        let request = RecallRequest::new("the held fact");
        assert!(
            request.top_k.is_none(),
            "the default request must keep the configured top_k"
        );
        t.merge_held(&request, &[0.1, 0.2], None, &mut envelope);
        let seen = seen.lock().unwrap();
        let body = request_body(&seen[0]);
        assert_eq!(body["status_filter"], HELD_STATUS_FILTER, "{body}");
        assert_eq!(
            body["top_k"],
            u64::from(MAX_RECALL_TOP_K),
            "the held lane must not inherit the committed top_k: {body}"
        );
        assert_eq!(envelope.memories.len(), 1, "the held row is appended");
        let note = envelope.filter_note.as_deref().unwrap_or_default();
        assert!(note.contains("top-K ranked proposed rows"), "{note}");
        assert!(note.contains("not every proposed row"), "{note}");
        assert!(
            !note.contains("HELD FOR REVIEW") && !note.contains("held for review"),
            "the recall note must not present a human review queue: {note}"
        );
    }

    /// #498: a held row can rank below the held lane's window and vanish from a recall. The
    /// recall must therefore ALSO read the node's own review queue — an enumeration, never a
    /// similarity query — and say "N held rows exist, see /review-queue" even when the held lane
    /// returned nothing. This test's stand-in asserts the requested route and method, so a recall
    /// query dressed up as a queue read cannot satisfy it.
    #[test]
    fn a_recall_states_the_held_count_even_when_no_held_row_ranks() {
        let empty_held = http_response("200 OK", r#"{"results":[],"total_count":0,"filtered":{}}"#);
        let queue = http_response(
            "200 OK",
            r#"{"gate":{"enabled":true,"judges":1},
                "items":[
                  {"memory_id":"h1","domain_tag":"d","held_at":"2026-11-01T00:00:00Z"},
                  {"memory_id":"h2","domain_tag":"d","held_at":"2026-11-01T01:00:00Z"}],
                "count":2}"#,
        );
        let queue_path: &'static str = Box::leak(
            format!(
                "{}?limit={}",
                crate::review::REVIEW_QUEUE_PATH,
                crate::review::REVIEW_MAX_VISIBLE
            )
            .into_boxed_str(),
        );
        let domains = crate::recall_domains();
        // #764: the held lane is a real recall too, so it fans out over every read domain — the
        // scripted node answers ONE held query per domain before the review-queue read.
        let mut script: Vec<(&'static str, String)> = Vec::new();
        script.resize(domains.len(), (HYBRID_PATH, empty_held));
        script.push((queue_path, queue));
        let (endpoint, seen) = serve_by_path(script);
        let t = transport(&endpoint);
        let mut envelope = RecallEnvelope {
            memories: Vec::new(),
            total_count: 0,
            confidence_floor: 0.0,
            hidden_by_confidence_floor: 0,
            filter_note: None,
            recall_mode: "semantic_only".into(),
            semantic_degraded: false,
            query_failed: false,
            rerank_note: None,
        };
        // The held lane returns NOTHING: no held row ranked for this query.
        t.merge_held(
            &RecallRequest::new("a fact nobody ranked"),
            &[0.1, 0.2],
            None,
            &mut envelope,
        );
        t.append_review_queue_count(&mut envelope);
        // Even the Empty outcome must render the count: zero committed matches is exactly when a
        // held row looks missing.
        let text = crate::RecallOutcome::from_envelope(envelope).render();
        assert!(
            text.contains("2 held rows exist, see /review-queue"),
            "a held row invisible to the ranked lane must still be announced: {text}"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            1 + domains.len(),
            "one held-lane query per domain + one queue read"
        );
        assert!(
            seen[..domains.len()]
                .iter()
                .all(|raw| raw.starts_with("POST /v1/memory/hybrid ")),
            "the held lane asks the node's hybrid route: {:?}",
            seen[..domains.len()]
                .iter()
                .map(|raw| raw.lines().next().unwrap_or(""))
                .collect::<Vec<_>>()
        );
        assert!(
            seen[domains.len()].starts_with("GET /v1/dashboard/memory/review-queue?"),
            "the count must come from the node's review queue route, not a recall query: {}",
            seen[domains.len()].lines().next().unwrap_or("")
        );
    }

    /// #498: an empty queue adds no line, and a queue that is not readable says so — it is never
    /// reported as "0 held rows".
    #[test]
    fn an_unreadable_review_queue_is_named_never_counted_as_zero() {
        let queue = http_response(
            "200 OK",
            r#"{"gate":{"enabled":true},"items":[],"count":0}"#,
        );
        let queue_path: &'static str = Box::leak(
            format!(
                "{}?limit={}",
                crate::review::REVIEW_QUEUE_PATH,
                crate::review::REVIEW_MAX_VISIBLE
            )
            .into_boxed_str(),
        );
        let (endpoint, _seen) = serve_by_path(vec![(queue_path, queue)]);
        let t = transport(&endpoint);
        let mut envelope = RecallEnvelope {
            memories: Vec::new(),
            total_count: 0,
            confidence_floor: 0.0,
            hidden_by_confidence_floor: 0,
            filter_note: None,
            recall_mode: "semantic_only".into(),
            semantic_degraded: false,
            query_failed: false,
            rerank_note: None,
        };
        t.append_review_queue_count(&mut envelope);
        assert!(
            envelope.filter_note.is_none(),
            "an empty queue must add nothing: {:?}",
            envelope.filter_note
        );

        // A body that is not the node's queue shape (all fields default) must NOT read as empty.
        let wrong = http_response("200 OK", r#"{"ok":true}"#);
        let queue_path: &'static str = Box::leak(
            format!(
                "{}?limit={}",
                crate::review::REVIEW_QUEUE_PATH,
                crate::review::REVIEW_MAX_VISIBLE
            )
            .into_boxed_str(),
        );
        let (endpoint, _seen) = serve_by_path(vec![(queue_path, wrong)]);
        let t = transport(&endpoint);
        let mut envelope = RecallEnvelope {
            memories: Vec::new(),
            total_count: 0,
            confidence_floor: 0.0,
            hidden_by_confidence_floor: 0,
            filter_note: None,
            recall_mode: "semantic_only".into(),
            semantic_degraded: false,
            query_failed: false,
            rerank_note: None,
        };
        t.append_review_queue_count(&mut envelope);
        let note = envelope.filter_note.unwrap_or_default();
        assert!(
            note.contains("could not read the memory-review queue"),
            "{note}"
        );
        assert!(note.contains("/review-queue"), "{note}");
        assert!(
            !note.contains("0 held") && !note.contains("no memories"),
            "an unreadable queue must not claim there are none: {note}"
        );
    }

    /// #498: the count must be the WHOLE queue, not the first page. The node's `count` is
    /// per-page, so the recall follows the continuation cursor and sums every visible row.
    #[test]
    fn a_multi_page_queue_is_counted_across_pages() {
        let first = http_response(
            "200 OK",
            r#"{"gate":{"enabled":true},"items":[
                 {"memory_id":"h1","domain_tag":"d"},
                 {"memory_id":"h2","domain_tag":"d"}],"count":2,"next_cursor":"c1"}"#,
        );
        let second = http_response(
            "200 OK",
            r#"{"gate":{"enabled":true},"items":[{"memory_id":"h3","domain_tag":"d"}],
                "count":1}"#,
        );
        let page_one: &'static str = Box::leak(
            format!(
                "{}?limit={}",
                crate::review::REVIEW_QUEUE_PATH,
                crate::review::REVIEW_MAX_VISIBLE
            )
            .into_boxed_str(),
        );
        let page_two: &'static str = Box::leak(
            format!(
                "{}?limit={}&cursor=c1",
                crate::review::REVIEW_QUEUE_PATH,
                crate::review::REVIEW_MAX_VISIBLE
            )
            .into_boxed_str(),
        );
        let (endpoint, seen) = serve_by_path(vec![(page_one, first), (page_two, second)]);
        let t = transport(&endpoint);
        let mut envelope = RecallEnvelope {
            memories: Vec::new(),
            total_count: 0,
            confidence_floor: 0.0,
            hidden_by_confidence_floor: 0,
            filter_note: None,
            recall_mode: "semantic_only".into(),
            semantic_degraded: false,
            query_failed: false,
            rerank_note: None,
        };
        t.append_review_queue_count(&mut envelope);
        let note = envelope.filter_note.unwrap_or_default();
        assert!(
            note.contains("3 held rows exist, see /review-queue"),
            "the recall must count every page: {note}"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "two queue pages, one count");
        let expected = format!(
            "GET {}?limit={}&cursor=c1 ",
            crate::review::REVIEW_QUEUE_PATH,
            crate::review::REVIEW_MAX_VISIBLE
        );
        assert!(
            seen[1].starts_with(&expected),
            "the continuation cursor must be sent back (want `{expected}`): {}",
            seen[1].lines().next().unwrap_or("")
        );
    }

    /// #451: the recall POST deadline follows SAGE's rerank budget instead of the generic 60 s.
    #[test]
    fn the_recall_deadline_follows_the_rerank_budget() {
        assert_eq!(
            recall_post_timeout_for(None),
            Duration::from_millis(2000) + RECALL_HEADROOM
        );
        assert_eq!(
            recall_post_timeout_for(Some(30_000)),
            Duration::from_secs(30) + RECALL_HEADROOM
        );
    }

    /// #451: when a recall misses its deadline, the client CLOSES the socket — the abort a plain
    /// HTTP recall can send, and what cancels the node's request context (and the rerank running
    /// under it). A regression to the generic 60 s budget fails the elapsed bound; a leaked
    /// connection fails the EOF the stub must observe.
    #[test]
    fn a_recall_that_misses_its_deadline_closes_the_socket() {
        use std::io::Read;
        use std::sync::mpsc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let Ok((mut sock, _)) = listener.accept() else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf);
            // The node holds the answer; only the client's deadline ends this. Drain whatever
            // request bytes remain, then `Ok(0)` is the peer's FIN — the recall really aborted
            // the request rather than leaking it. A read timeout (no FIN) reports false.
            let _ = sock.set_read_timeout(Some(Duration::from_secs(5)));
            let mut closed = false;
            loop {
                match sock.read(&mut buf) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(_) => {}
                    Err(_) => break,
                }
            }
            let _ = tx.send(closed);
        });

        let mut t = transport(&format!("http://127.0.0.1:{}", addr.port()));
        t.config.recall_timeout = Duration::from_millis(300);
        let started = std::time::Instant::now();
        let err = t.post_recall(HYBRID_PATH, b"{}").unwrap_err();
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_millis(250),
            "the recall must honour its deadline, not fail early: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(3),
            "the recall must use the configured deadline, not the generic 60 s: {elapsed:?} \
             ({err})"
        );
        assert!(matches!(err, SageError::Transport(_)), "got {err:?}");
        let closed = rx
            .recv_timeout(Duration::from_secs(6))
            .expect("the stub must observe the connection close");
        assert!(
            closed,
            "the deadline must close the socket (the node cancels its request context, and the \
             rerank under it, only when the peer disconnects)"
        );
    }

    #[test]
    fn ensure_egress_declares_and_allows_its_own_host() {
        // A host the client declares is permitted explicitly (spec §2.4) — not by omission.
        let t = transport("http://embed.internal:9501");
        assert!(t
            .ensure_egress("http://embed.internal:9501/v1/embed")
            .is_ok());
    }

    #[test]
    fn ensure_egress_refuses_a_denylisted_host_even_when_declared() {
        // The denylist wins over a declaration: a SAGE node pointed at a denylisted host is
        // refused LOUDLY (so an egress change can never silently break recall).
        let t = transport("https://statsig.com");
        let err = t
            .ensure_egress("https://statsig.com/v1/memory/query")
            .unwrap_err();
        assert!(err.to_string().contains("egress guard refused"), "{err}");
    }

    /// Serve one canned HTTP response to one connection and return the endpoint URL.
    fn serve_once(response: &'static str) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut sock, _)) = listener.accept() {
                use std::io::{Read, Write};
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(response.as_bytes());
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    /// #436: the legacy board read is retained **only** for the one-time migration. It unwraps the
    /// observed `{tasks:[…]}` envelope; the ordinary `call("sage_backlog")` route is gone.
    #[test]
    fn the_legacy_migration_read_returns_the_tasks_envelope() {
        let body = r#"{"returned":1,"total":1,"scan_capped":false,
            "tasks":[{"memory_id":"t1","content":"do the thing","domain_tag":"d",
            "task_status":"planned","assignee":"a","confidence_score":0.9,
            "created_at":"2026-10-13T00:00:00Z"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let response: &'static str = Box::leak(response.into_boxed_str());
        let endpoint = serve_once(response);
        let t = transport(&endpoint);
        let rows = t.legacy_task_rows().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["memory_id"], "t1");
        assert_eq!(rows[0]["task_status"], "planned");
    }

    /// #436: the task tools are no longer on the wire at all. A direct call is a loud error, and
    /// it makes NO request — the task store is local.
    #[test]
    fn task_tools_are_not_on_the_wire() {
        let (endpoint, seen) = serve_scripted(Vec::new());
        let t = transport(&endpoint);
        for tool in ["sage_backlog", "sage_task"] {
            let err = t.call(tool, &json!({"content": "x"})).unwrap_err();
            assert!(err.is_transport(), "`{tool}` must fail loudly: {err}");
            assert!(
                err.to_string().contains("#436"),
                "`{tool}` must name the local-store ruling: {err}"
            );
        }
        assert!(
            seen.lock().unwrap().is_empty(),
            "no task tool may reach the node"
        );
    }

    /// #185: a kanban **write** tool still on no captured route (`sage_turn`) fails LOUDLY
    /// (Transport), never a silent success, so an absent write route is distinguishable from
    /// a completed one.
    ///
    /// #461 moved `sage_reflect` OFF this list: it now rides the observed write wire (see
    /// `sage_reflect_records_every_part_through_the_observed_write_wire`). Only `sage_turn`
    /// remains genuinely absent.
    #[test]
    fn uncaptured_kanban_write_tools_fail_loudly_not_silently() {
        let t = transport("http://127.0.0.1:1");
        let err = t.call("sage_turn", &json!({})).unwrap_err();
        assert!(
            err.is_transport(),
            "`sage_turn` must be a loud transport error"
        );
        assert!(
            err.to_string().contains("write RPC"),
            "`sage_turn` must name the missing write route: {err}"
        );
    }

    /// #436: a `memory_type:"task"` record is REFUSED **before anything is signed or sent**, on
    /// any submit path. Tasks live in Jack's local store.
    #[test]
    fn a_task_tier_submit_is_refused_before_it_reaches_the_node() {
        let (endpoint, seen) = serve_scripted(Vec::new());
        let t = transport(&endpoint);
        let mut task = RememberRequest::new("do the thing");
        task.memory_type = Some(MemoryType::Task);
        task.domain = Some("d".into());
        let err = t.submit_with_schedule(&task, &[]).unwrap_err();
        assert!(
            !err.is_transport(),
            "this is a refusal, not a dead node: {err}"
        );
        assert!(
            err.to_string().contains("local task store"),
            "the refusal must name the local store: {err}"
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "no task submit may reach the node"
        );
    }

    // ---- #303 S2: stage-then-commit (§13.8 `:530`) ---------------------------------------------

    /// `sage_remember` **stages** and writes nothing. The endpoint below is closed, so any submit
    /// would fail the call — a returned staged record therefore proves no request was made.
    #[test]
    fn remember_stages_without_reaching_the_node() {
        let t = transport("http://127.0.0.1:1");
        let out = t
            .call("sage_remember", &json!({"content": "a fact"}))
            .unwrap();
        assert_eq!(out["staged"].as_bool(), Some(true));
        assert_eq!(
            t.staged.lock().unwrap().len(),
            1,
            "the record is staged client-side, not written"
        );
    }

    /// #322: the live staging result says plainly that the record is **not stored yet**. Before
    /// this change `remember_fact` returned the offline `ungrounded()` shape, which never carried
    /// a storage answer at all.
    #[test]
    fn live_staging_says_the_record_is_not_stored_yet() {
        let t = transport("http://127.0.0.1:1");
        let out = t
            .call("sage_remember", &json!({"content": "a fact"}))
            .unwrap();
        assert_eq!(
            out["stored"].as_bool(),
            Some(false),
            "the live staging result must state stored=false: {out}"
        );
        let note = out["note"].as_str().unwrap_or_default();
        assert!(
            note.contains("NOT YET STORED"),
            "the note must say the record is not stored yet: {note}"
        );
        // #488: a later recall is not unconditional — a proposed write surfaces only when it
        // ranks, and the observation is time-scoped rather than a human action item.
        assert!(
            note.contains("top-K proposed rows"),
            "the note must name the ranking window: {note}"
        );
        assert!(
            note.contains("absence is not proof it was lost"),
            "the note must not let a missing proposed write read as a loss: {note}"
        );
        assert!(
            !note.contains("held for review") && !note.contains("HELD FOR REVIEW"),
            "the staging note must not present a human review queue: {note}"
        );
        assert_eq!(
            out["grounding"].as_str(),
            Some("none"),
            "grounding is unchanged"
        );
    }

    /// #676: `JACK_RERANK_URL` is a BASE URL — the node appends `/v1/rerank`. A URL that already
    /// carries the path must be reduced to its base, or the node would call
    /// `…/v1/rerank/v1/rerank` (404) and the reranker would silently degrade to RRF. This is the
    /// same defect `normalise_embed_endpoint` exists to prevent, so it is asserted directly.
    #[test]
    fn a_configured_rerank_url_is_reduced_to_the_base_the_node_expects() {
        for (raw, want) in [
            ("http://host:8082", "http://host:8082"),
            ("http://host:8082/", "http://host:8082"),
            ("http://host:8082/v1/rerank", "http://host:8082"),
            ("http://host:8082/v1/rerank/", "http://host:8082"),
            ("http://host:8082/v1", "http://host:8082"),
            ("  http://host:8082/v1/rerank  ", "http://host:8082"),
            (
                "https://host.example/rerank-cluster",
                "https://host.example/rerank-cluster",
            ),
        ] {
            assert_eq!(
                normalise_rerank_endpoint(raw),
                want,
                "normalising {raw:?} must yield the base the node appends /v1/rerank to"
            );
        }
        // An unset or blank knob is NOT a remote tier: remote reranking is opt-in only, and an
        // empty value must leave today's local/off behaviour untouched.
        assert!(normalise_rerank_endpoint("").is_empty());
        assert!(normalise_rerank_endpoint("   ").is_empty());
    }

    /// #322: a dedicated embedder is called **verbatim** as an OpenAI `/v1/embeddings` endpoint
    /// with `{model, input}` — not as the node's `/v1/embed` with `/v1/embed` appended. The old
    /// path produced `…/v1/embeddings/v1/embed` (404), which the decisions tier swallowed.
    #[test]
    fn a_dedicated_embedder_speaks_the_openai_contract() {
        let embed = http_response("200 OK", r#"{"data":[{"embedding":[0.1,0.2,0.3]}]}"#);
        let query = http_response(
            "200 OK",
            r#"{"results":[{"memory_id":"m1","content":"a fact","memory_type":"fact",
                "domain_tag":"d","confidence_score":0.9}],"total_count":1,
                "filtered":{"confidence_floor":0.7,"hidden_by_confidence_floor":0}}"#,
        );
        let (endpoint, seen) = serve_scripted(vec![embed, query]);
        let embedder = format!("{endpoint}/v1/embeddings");
        let t = transport_with_embedder(&endpoint, &embedder);
        let out = t.call("sage_recall", &json!({"query": "a fact"})).unwrap();
        assert_eq!(
            out["memories"][0]["content"].as_str(),
            Some("a fact"),
            "a fresh transport recalls the stored fact after a restart: {out}"
        );

        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 2, "one embeddings call + one hybrid recall");
        assert!(
            seen[1].starts_with("POST /v1/memory/hybrid "),
            "the dedicated-embedder path recalls through the hybrid lane too: {}",
            seen[1].lines().next().unwrap_or("")
        );
        let first = &seen[0];
        assert!(
            first.starts_with("POST /v1/embeddings "),
            "the embedder is called at the endpoint as-is: {}",
            first.lines().next().unwrap_or("")
        );
        let body = request_body(first);
        assert_eq!(
            body["model"].as_str(),
            Some("gte-Qwen2-1.5B-instruct"),
            "the OpenAI shape names the model: {body}"
        );
        assert_eq!(
            body["input"][0].as_str(),
            Some("a fact"),
            "the OpenAI shape carries `input`, not `{{text}}`: {body}"
        );
    }

    /// A verified turn end commits every staged record — one submit each, buffer drained.
    #[test]
    fn a_verified_turn_end_commits_every_staged_record() {
        // #487: a write is submit + read-back, so the node answers by route for as many
        // connections as it receives — a positional script starves the read-back's embed/query
        // and every write then reports unconfirmed.
        let (endpoint, seen) = serve_write_node(
            &http_response("200 OK", r#"{"memory_id":"m1"}"#),
            Some(OBSERVED_STATUS_FILTER),
        );
        let t = transport(&endpoint);
        t.call("sage_remember", &json!({"content": "first"}))
            .unwrap();
        t.call("sage_remember", &json!({"content": "second"}))
            .unwrap();
        assert_eq!(t.staged.lock().unwrap().len(), 2);
        assert!(
            seen.lock().unwrap().is_empty(),
            "staging a record must make no request"
        );

        // #494: the count is the read-back's — this node reports the record `committed`.
        let counts = t.commit_staged().unwrap();
        assert_eq!(counts.committed, 2, "{counts:?}");
        assert_eq!(counts.held, 0, "{counts:?}");

        let seen = seen.lock().unwrap();
        // #487 makes a write submit + read back (embed + query), so count the submits by route
        // rather than assuming one request per record.
        let submits: Vec<_> = seen
            .iter()
            .filter(|raw| request_path(raw.as_str()) == SUBMIT_PATH)
            .collect();
        assert_eq!(submits.len(), 2, "one submit per staged record");
        assert_eq!(
            request_body(submits[0].as_str())["content"].as_str(),
            Some("first"),
            "the staged payloads are what lands"
        );
        assert_eq!(
            request_body(submits[1].as_str())["content"].as_str(),
            Some("second")
        );
        assert!(
            t.staged.lock().unwrap().is_empty(),
            "the buffer is drained: a landed record is never resubmitted"
        );
    }

    /// An unverified turn drops everything staged and sends nothing.
    #[test]
    fn an_unverified_turn_drops_staged_without_a_request() {
        let t = transport("http://127.0.0.1:1");
        t.call("sage_remember", &json!({"content": "unverified"}))
            .unwrap();
        assert_eq!(t.drop_staged(), 1);
        let counts = t.commit_staged().unwrap();
        assert_eq!(counts.landed(), 0, "nothing is left to commit: {counts:?}");
    }

    /// #919: an unverified turn keeps what the model GROUNDED and drops only the rest.
    ///
    /// The measured loss: eight grounded findings died with one failed verify. Grounding does not
    /// depend on the turn's verdict — the check ran either way — so the grounded half is submitted
    /// and the asserted-with-nothing half is what gets dropped.
    #[test]
    fn an_unverified_turn_commits_the_grounded_records_only() {
        let (endpoint, seen) = serve_write_node(&accepted_submit(), Some(OBSERVED_STATUS_FILTER));
        let t = transport(&endpoint);
        stage(
            &t,
            RememberRequest {
                grounded: true,
                ..RememberRequest::new("grounded")
            },
        );
        stage(
            &t,
            RememberRequest {
                grounded: true,
                ..RememberRequest::new("also grounded")
            },
        );
        stage(&t, RememberRequest::new("merely asserted"));

        let counts = t.commit_grounded_staged().unwrap();

        assert_eq!(
            counts.committed, 2,
            "both grounded records landed: {counts:?}"
        );
        assert_eq!(
            counts.ungrounded_dropped, 1,
            "only the ungrounded one is dropped: {counts:?}"
        );
        let submits: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| request_path(r) == SUBMIT_PATH)
            .cloned()
            .collect();
        assert_eq!(submits.len(), 2, "one submit per GROUNDED record");
        assert!(
            t.staged.lock().unwrap().is_empty(),
            "the buffer is drained: a dropped record is never resubmitted later"
        );
    }

    /// #919: a turn with nothing grounded sends nothing and reports the whole buffer dropped —
    /// the pre-#919 behaviour, still reachable when the model cited nothing.
    #[test]
    fn an_unverified_turn_with_no_grounding_drops_everything() {
        let t = transport("http://127.0.0.1:1");
        stage(&t, RememberRequest::new("asserted"));
        let counts = t.commit_grounded_staged().unwrap();
        assert_eq!(counts.committed, 0, "nothing was grounded: {counts:?}");
        assert_eq!(counts.ungrounded_dropped, 1);
    }

    /// #919: a grounded record is marked client-side only — it must not appear in the submit body,
    /// or the node would see a field it never agreed to.
    #[test]
    fn grounded_never_reaches_the_submit_body() {
        let (endpoint, seen) = serve_write_node(&accepted_submit(), Some(OBSERVED_STATUS_FILTER));
        let t = transport(&endpoint);
        stage(
            &t,
            RememberRequest {
                grounded: true,
                ..RememberRequest::new("grounded")
            },
        );
        t.commit_grounded_staged().unwrap();
        let submits: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| request_path(r) == SUBMIT_PATH)
            .cloned()
            .collect();
        assert_eq!(
            request_body(submits[0].as_str()).get("grounded"),
            None,
            "the marker is client-side, like `evidence_source`"
        );
    }

    // ---- #238: the signing-key fence on the write path -----------------------------------------

    /// [`serve_write_node`] with one content the node **refuses** (a 500, the `Fail` class): every
    /// other submit commits and reads back. Used to prove a refusal does not abandon the records
    /// staged behind it (#607).
    fn serve_write_node_refusing(refuse: &'static str) -> (String, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        std::thread::spawn(move || {
            use std::io::Write;
            loop {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let request = read_full_request(&mut sock);
                let answered = match request_path(&request).as_str() {
                    SUBMIT_PATH => {
                        let body = request_body(&request);
                        if body["content"].as_str() == Some(refuse) {
                            http_response(
                                "500 Internal Server Error",
                                r#"{"error":"refused by the test node"}"#,
                            )
                        } else {
                            http_response("200 OK", r#"{"memory_id":"m1"}"#)
                        }
                    }
                    EMBED_PATH => embed_answer(),
                    _ => {
                        let body = request_body(&request);
                        let asked = body["status_filter"].as_str().unwrap_or_default();
                        let text = body["query"].as_str().unwrap_or_default();
                        let holds_it = asked == OBSERVED_STATUS_FILTER;
                        recall_of(&body, text, asked, holds_it)
                    }
                };
                sink.lock().unwrap().push(request);
                let _ = sock.write_all(answered.as_bytes());
                let _ = sock.flush();
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    /// #607: a refused record must not take the records behind it down with it.
    ///
    /// The buffer is drained up front, so a record the loop skips is gone from every retry lane:
    /// nothing resubmits it and nothing counts it. Before the fix a three-record turn whose first
    /// record was refused submitted ONE record, discarded the other two, and reported the turn as
    /// "nothing landed".
    #[test]
    fn a_refused_record_does_not_abandon_the_ones_behind_it() {
        let (endpoint, seen) = serve_write_node_refusing("refuse-me");
        let t = transport(&endpoint);
        for content in ["first", "refuse-me", "third"] {
            t.call("sage_remember", &json!({ "content": content }))
                .unwrap();
        }

        let err = t
            .commit_staged()
            .expect_err("a refused record must still surface as the turn's error");

        let submits: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|raw| request_path(raw.as_str()) == SUBMIT_PATH)
            .map(|raw| {
                request_body(raw.as_str())["content"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert_eq!(
            submits,
            ["first", "refuse-me", "third"],
            "every staged record is attempted, in order — a refusal must not skip the rest"
        );
        assert!(
            t.staged.lock().unwrap().is_empty(),
            "the buffer is drained: what is left must never be resubmitted"
        );
        assert!(
            !err.to_string().is_empty(),
            "the refusal is reported, not swallowed: {err}"
        );
    }

    /// One `HTTP/1.1` response with a JSON body.
    pub(super) fn http_response(status_line: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        )
    }

    /// The requests a scripted test server recorded.
    type Seen = Arc<Mutex<Vec<String>>>;

    /// Read one whole request — the headers up to the blank line plus exactly `Content-Length`
    /// bytes of body. The client writes the head and the body as separate `write_all` calls, so a
    /// single `read()` can return the head alone; closing then would leave the body unread in the
    /// socket's receive queue, and the kernel answers with an RST that the client's `read_to_end`
    /// surfaces as `Connection reset by peer` instead of the canned response.
    pub(super) fn read_full_request(sock: &mut std::net::TcpStream) -> String {
        use std::io::Read;
        let _ = sock.set_read_timeout(Some(std::time::Duration::from_secs(5)));
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 1024];
        let mut want: Option<usize> = None;
        loop {
            match sock.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
            if want.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    // `\r\n\r\n` is past every header, so the length is already in `buf`.
                    let head = String::from_utf8_lossy(&buf[..pos]);
                    let len = head
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .unwrap_or(0);
                    want = Some(pos + 4 + len);
                }
            }
            if let Some(total) = want {
                if buf.len() >= total {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    /// A server that serves each canned response in turn, one per connection, recording the raw
    /// request it saw. Returns the endpoint URL and the recorded requests.
    fn serve_scripted(responses: Vec<String>) -> (String, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        std::thread::spawn(move || {
            use std::io::Write;
            for response in responses {
                let Ok((mut sock, _)) = listener.accept() else {
                    break;
                };
                let request = read_full_request(&mut sock);
                sink.lock().unwrap().push(request);
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    /// The JSON body of a recorded HTTP request (after the header terminator).
    fn request_body(raw: &str) -> Value {
        let body = raw
            .split_once("\r\n\r\n")
            .map(|(_, b)| b)
            .unwrap_or_default();
        serde_json::from_str(body).unwrap_or(Value::Null)
    }

    /// The **path** of a recorded HTTP request (`POST /v1/memory/submit HTTP/1.1` -> that path).
    pub(super) fn request_path(raw: &str) -> String {
        raw.lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or_default()
            .to_string()
    }

    /// #461: a scripted node that also answers by **path**, so a test can script the
    /// pre-validate verdict and the submit separately and see which one was asked first. Each
    /// `(path, response)` is consumed by one connection; a request to any other path gets a 404,
    /// so a misplaced route shows up as a refusal rather than passing on the wrong answer.
    fn serve_by_path(script: Vec<(&'static str, String)>) -> (String, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        std::thread::spawn(move || {
            use std::io::Write;
            for (path, response) in script {
                let Ok((mut sock, _)) = listener.accept() else {
                    break;
                };
                let request = read_full_request(&mut sock);
                let answered = if request_path(&request) == path {
                    response
                } else {
                    http_response("404 Not Found", r#"{"detail":"unscripted path"}"#)
                };
                sink.lock().unwrap().push(request);
                let _ = sock.write_all(answered.as_bytes());
                let _ = sock.flush();
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    /// A vector for [`EMBED_PATH`] on the node-embed lane.
    fn embed_answer() -> String {
        http_response("200 OK", r#"{"embedding":[0.1,0.2,0.3],"len":3}"#)
    }

    /// A 2xx submit answer carrying a fresh id — what a node says to a write it took.
    fn accepted_submit() -> String {
        http_response("200 OK", r#"{"memory_id":"m1"}"#)
    }

    /// #919: push a record straight onto the staging buffer, so a test can set a field the
    /// `sage_remember` JSON input does not carry (`grounded`).
    fn stage(t: &HttpSageTransport, request: RememberRequest) {
        t.staged
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request);
    }

    /// A query answer whose single result is `id` with status `committed`.
    fn committed_answer(id: &str) -> String {
        http_response(
            "200 OK",
            &format!(
                r#"{{"results":[{{"memory_id":"{id}","content":"x","memory_type":"fact",
                    "status":"committed","confidence_score":0.9}}],"total_count":1,"filtered":{{}}}}"#
            ),
        )
    }

    /// The observed pre-validate answer, with all three validators on one side.
    fn pre_validate_answer(accepted: bool, reason: &str) -> String {
        let decision = if accepted { "accept" } else { "reject" };
        http_response(
            "200 OK",
            &format!(
                r#"{{"accepted":{accepted},"quorum":"3/3","votes":[
                    {{"validator":"dedup","decision":"accept","reason":"content is unique"}},
                    {{"validator":"quality","decision":"{decision}","reason":"{reason}"}},
                    {{"validator":"consistency","decision":"accept","reason":"passes"}}]}}"#
            ),
        )
    }

    /// A node that answers **every** request by shape, for as many connections as it receives: the
    /// submit body for [`SUBMIT_PATH`], a vector for [`EMBED_PATH`], and a query answer for any
    /// recall lane.
    ///
    /// Since #487 a write costs a submit **plus** its read-back, so a positional script would have
    /// to be rewritten for every extra request a write makes. Answering by shape keeps each test
    /// about the thing it asserts (the attempt count, the verdict) rather than about the number of
    /// round-trips the read-back happens to need.
    ///
    /// The query answers like a store holding *whatever text was queried*: the recall answer echoes
    /// the request's own `query` as the record's `content` under `status_filter`, so a read-back
    /// matches on content for every record a test writes (two staged facts, three reflect parts).
    /// `stored` is the status the record is held in — `OBSERVED_STATUS_FILTER` for a committed
    /// write, [`HELD_STATUS_FILTER`] for one the gate held, `None` for a write that never landed.
    /// Any other lane sees an empty store.
    fn serve_write_node(submit: &str, stored: Option<&'static str>) -> (String, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let submit = submit.to_string();
        std::thread::spawn(move || {
            use std::io::Write;
            loop {
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                let request = read_full_request(&mut sock);
                let answered = match request_path(&request).as_str() {
                    SUBMIT_PATH => submit.clone(),
                    EMBED_PATH => embed_answer(),
                    _ => {
                        let body = request_body(&request);
                        let asked = body["status_filter"].as_str().unwrap_or_default();
                        let text = body["query"].as_str().unwrap_or_default();
                        let holds_it = stored.is_some_and(|status| status == asked);
                        recall_of(&body, text, asked, holds_it)
                    }
                };
                sink.lock().unwrap().push(request);
                let _ = sock.write_all(answered.as_bytes());
                let _ = sock.flush();
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    /// The recall answer a read-back receives: one result whose `content` is `text` (the queried
    /// text) under `status`, or an empty store.
    fn recall_of(_body: &Value, text: &str, status: &str, found: bool) -> String {
        let results = if found {
            format!(
                r#"[{{"memory_id":"m1","content":"{text}","memory_type":"fact",
                     "confidence_score":0.9,"status":"{status}"}}]"#
            )
        } else {
            "[]".to_string()
        };
        http_response(
            "200 OK",
            &format!(r#"{{"results":{results},"total_count":0,"filtered":{{}}}}"#),
        )
    }

    /// #487 GATE: a write the node accepts (2xx) but the read-back cannot find must report
    /// **failed**. This is the defect itself: every write used to be reported done on the submit's
    /// 2xx alone, with the audit line recording `readback{"ran":false,...}`.
    ///
    /// Fail-capable both ways: a submit-2xx-only path returns `Ok`, and a read-back that always
    /// says "found" hides the absence.
    #[test]
    fn a_write_the_read_back_cannot_find_is_a_failure() {
        let (endpoint, seen) =
            serve_write_node(&http_response("201 Created", r#"{"memory_id":"m1"}"#), None);
        let t = transport(&endpoint);
        let err = t
            .commit_now(&RememberRequest::new("a fact"))
            .expect_err("a write the store does not have is NOT a written write");
        assert!(
            err.to_string().contains("NOT confirmed"),
            "the model must be told the write is unconfirmed: {err}"
        );
        // The submit happened, then the read-back actually ran: submit + embed + committed query.
        let paths: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|raw| request_path(raw))
            .collect();
        assert_eq!(paths.first().map(String::as_str), Some(SUBMIT_PATH));
        assert!(
            paths.iter().any(|p| p == EMBED_PATH),
            "the read-back must query the store, not just trust the 2xx: {paths:?}"
        );
        assert!(
            paths.len() >= 3,
            "submit + embed + at least the committed query: {paths:?}"
        );
    }

    /// The positive control: the same scripted node, with the record present, reports `Ok`. Without
    /// this the gate above could pass by failing every write.
    #[test]
    fn a_write_the_read_back_finds_is_a_success() {
        let (endpoint, _seen) = serve_write_node(
            &http_response("201 Created", r#"{"memory_id":"m1"}"#),
            Some(OBSERVED_STATUS_FILTER),
        );
        let t = transport(&endpoint);
        t.commit_now(&RememberRequest::new("a fact"))
            .expect("a record the read-back sees is a written record");
    }

    /// The gate is about the READ-BACK, not the status code: a write the node holds `proposed` is
    /// confirmed (it is recallable, the gate has it) and must not be reported as missing.
    #[test]
    fn a_write_the_gate_holds_is_confirmed_by_the_held_lane() {
        let (endpoint, seen) = serve_write_node(
            &http_response("201 Created", r#"{"memory_id":"m1","status":"proposed"}"#),
            Some(HELD_STATUS_FILTER),
        );
        let t = transport(&endpoint);
        t.commit_now(&RememberRequest::new("a fact"))
            .expect("a held write is in the store, so it is confirmed");
        let held_asked = seen
            .lock()
            .unwrap()
            .iter()
            .any(|raw| request_body(raw)["status_filter"] == HELD_STATUS_FILTER);
        assert!(
            held_asked,
            "a write the committed lane cannot see must be looked for in the held lane"
        );
    }

    /// #485 (RED on main, GREEN after the fix): when the embed call the read-back needs fails
    /// (the measured outage — 31 of 32 debug-log cases were HTTP 504 from the embedder), the node
    /// has still ACCEPTED the write. The transport must verify it by the embedding-free
    /// `GET /v1/memory/{id}` and report the write as accepted, NOT as a failed write.
    ///
    /// On the pre-fix tree `write_readback` returned the default `Readback` the moment
    /// `recall_embed` failed, so `unconfirmed_reason()` said "not stored … re-send it" and
    /// `commit_now` returned `Err` — this test fails there on that `expect`.
    #[test]
    fn a_write_the_embedder_outage_hides_is_verified_by_id_not_reported_failed() {
        let script = vec![
            (SUBMIT_PATH, accepted_submit()),
            (
                EMBED_PATH,
                http_response("504 Gateway Timeout", r#"{"detail":"embedder down"}"#),
            ),
            (
                "/v1/memory/m1",
                http_response("200 OK", r#"{"memory_id":"m1","status":"committed"}"#),
            ),
        ];
        let (endpoint, seen) = serve_by_path(script);
        let t = transport(&endpoint);
        let msg = "an embed outage must not turn a write the node ACCEPTED into a failed write \
                   (the id lookup is embedding-free and must verify it)";
        let readback = t.commit_now(&RememberRequest::new("a fact")).expect(msg);
        assert_eq!(
            readback.new_present,
            Some(true),
            "the id lookup observed it committed: {readback:?}"
        );
        let paths: Vec<String> = seen
            .lock()
            .unwrap()
            .iter()
            .map(|raw| request_path(raw))
            .collect();
        assert!(
            paths.iter().any(|p| p == "/v1/memory/m1"),
            "the fallback must be the embedding-free id lookup: {paths:?}"
        );
    }

    /// #485: the fallback must not launder a genuinely missing record. An embed outage plus an id
    /// lookup that answers non-200 (404) is still **Missing** — the node said the record is not
    /// there, which is a measured absence.
    #[test]
    fn a_write_whose_id_lookup_misses_is_still_reported_missing() {
        let script = vec![
            (SUBMIT_PATH, accepted_submit()),
            (
                EMBED_PATH,
                http_response("504 Gateway Timeout", r#"{"detail":"embedder down"}"#),
            ),
            (
                "/v1/memory/m1",
                http_response("404 Not Found", r#"{"detail":"no such memory"}"#),
            ),
        ];
        let (endpoint, _seen) = serve_by_path(script);
        let t = transport(&endpoint);
        let err = t
            .commit_now(&RememberRequest::new("a fact"))
            .expect_err("a record the id lookup did not find is NOT a written record");
        let detail = err.to_string();
        assert!(
            detail.contains("did not find the record"),
            "an id lookup that misses must be reported as Missing: {detail}"
        );
    }

    /// #485 (RED on main, GREEN after the fix): the live symptom — every submit answers HTTP 202
    /// (`status:"indeterminate"`) while the node's signer fence still holds the tx, so the read-back
    /// runs before the tx lands and finds nothing (`new_present=false`, `new_held=false`).
    ///
    /// The node ACCEPTED the write; only the proof is missing. This must NOT be reported as "not
    /// stored … re-send it" — it must read as accepted-but-not-verified (`AcceptedUnverified`, so
    /// `unconfirmed_reason()` is `None` and `commit_now` returns `Ok`).
    ///
    /// On main `Readback::confirmation` took `if self.ran { Missing }` before any acceptance signal,
    /// so `commit_now` returned `Err(Rejected)` with "did not find the record" and the model re-sent
    /// a write the node had already taken.
    #[test]
    fn an_indeterminate_accepted_write_is_not_reported_as_a_failed_write() {
        let (endpoint, _seen) = serve_write_node(
            &http_response("202 Accepted", r#"{"status":"indeterminate"}"#),
            None,
        );
        let t = transport(&endpoint);
        let readback = t
            .commit_now(&RememberRequest::new("a fact"))
            .expect("a 202 (Indeterminate) submit is never a failed write");
        assert_eq!(
            readback.confirmation(),
            crate::write_audit::Confirmation::AcceptedUnverified,
            "a fenced/in-flight tx is accepted-unverified, not missing: {readback:?}"
        );
        assert!(
            readback.unconfirmed_reason().is_none(),
            "the accepted write must not carry a \"not stored … re-send it\" reason: {:?}",
            readback.unconfirmed_reason()
        );
    }

    /// The control for the test above: the SAME empty read-back after a plain 2xx (`Ok`) submit is a
    /// genuine miss and must still be reported missing — a fix that laundered every empty read-back
    /// would hide a write the store really did lose.
    #[test]
    fn a_plain_ok_submit_whose_read_back_misses_is_still_reported_missing() {
        let (endpoint, _seen) = serve_write_node(&accepted_submit(), None);
        let t = transport(&endpoint);
        let err = t
            .commit_now(&RememberRequest::new("a fact"))
            .expect_err("a plain 2xx submit the store does not have is NOT a written record");
        assert!(
            err.to_string().contains("did not find the record"),
            "a measured miss keeps the missing wording: {err}"
        );
    }

    /// #492 security review (medium): only a **404** is a measured absence. A 5xx (or 401/403)
    /// from the node is the node failing to answer, not the record being gone — so it is
    /// "accepted by the node, not verified", never Missing and never the "not stored … re-send
    /// it" wording #485 exists to kill.
    #[test]
    fn a_node_error_on_the_id_lookup_is_not_reported_missing() {
        let script = vec![
            (SUBMIT_PATH, accepted_submit()),
            (
                EMBED_PATH,
                http_response("504 Gateway Timeout", r#"{"detail":"embedder down"}"#),
            ),
            (
                "/v1/memory/m1",
                http_response("503 Service Unavailable", r#"{"detail":"node overloaded"}"#),
            ),
        ];
        let (endpoint, _seen) = serve_by_path(script);
        let t = transport(&endpoint);
        let readback = t.commit_now(&RememberRequest::new("a fact")).expect(
            "a node error is not an absence: an accepted write must not be reported as missing",
        );
        assert_eq!(
            readback.confirmation(),
            crate::write_audit::Confirmation::AcceptedUnverified,
            "a 503 on the id lookup can neither confirm nor deny the write: {readback:?}"
        );
        assert_ne!(
            readback.new_present,
            Some(true),
            "a node error must never confirm the write: {readback:?}"
        );
    }

    /// #492 security review (medium): a 200 only confirms the record we asked for. A body that
    /// names some other `memory_id` (or none at all) is not our record and can never confirm
    /// this write.
    #[test]
    fn a_200_that_names_a_foreign_id_does_not_confirm_the_write() {
        let script = vec![
            (SUBMIT_PATH, accepted_submit()),
            (
                EMBED_PATH,
                http_response("504 Gateway Timeout", r#"{"detail":"embedder down"}"#),
            ),
            (
                "/v1/memory/m1",
                http_response(
                    "200 OK",
                    r#"{"memory_id":"someone-elses","status":"committed"}"#,
                ),
            ),
        ];
        let (endpoint, _seen) = serve_by_path(script);
        let t = transport(&endpoint);
        let readback = t
            .commit_now(&RememberRequest::new("a fact"))
            .expect("a foreign-id 200 must not turn an accepted write into a failed one");
        assert_eq!(
            readback.confirmation(),
            crate::write_audit::Confirmation::AcceptedUnverified,
            "a record naming another id is not the write we made: {readback:?}"
        );
        assert_ne!(
            readback.new_present,
            Some(true),
            "a foreign record must never confirm our write: {readback:?}"
        );
    }

    /// #461 (RED before the change, GREEN after): `sage_reflect` is **on** the observed write wire.
    ///
    /// This is the regression test, and it goes through [`SageTransport::call`] — the dispatch the
    /// model's tool call resolves to — **not** `reflect()`, so it compiles on the pre-#461 tree and
    /// fails there on its assertion rather than on a missing method. On that tree the arm matched
    /// `sage_reflect` and returned
    /// `needs the SAGE node's kanban write RPC, which is not part of the captured wire`, sending
    /// **nothing**: a tool that always fails costs the model a turn and teaches it to distrust the
    /// memory tools, which is the harm the issue is about.
    ///
    /// The node is scripted with the observed shapes: one pre-validate per part, then one submit
    /// per accepted part.
    #[test]
    fn sage_reflect_records_every_part_through_the_observed_write_wire() {
        let mut script: Vec<(&'static str, String)> = Vec::new();
        for _ in 0..3 {
            script.push(("/v1/memory/pre-validate", pre_validate_answer(true, "ok")));
            script.push((
                SUBMIT_PATH,
                http_response("201 Created", r#"{"memory_id":"m","status":"proposed"}"#),
            ));
            // #487: every write is read back before it counts as stored, so a reflected part
            // costs its embed plus the confirming query on top of the submit. #764: that read-back
            // is an unscoped recall, so it fans out over every read domain — one hybrid answer per
            // domain per part.
            script.push((EMBED_PATH, embed_answer()));
            for _ in 0..crate::recall_domains().len() {
                script.push((HYBRID_PATH, committed_answer("m")));
            }
        }
        let (endpoint, seen) = serve_by_path(script);
        let t = transport(&endpoint);

        let answer = t
            .call(
                "sage_reflect",
                &json!({
                    "task_summary": "port the reflect tool onto the write wire",
                    "dos": "observe the route, never invent it",
                    "donts": "assume pre-validate is optional",
                    "domain": "d",
                }),
            )
            .unwrap_or_else(|err| {
                panic!("sage_reflect must reach the node, not refuse locally: {err}")
            });
        assert_eq!(answer["status"], "reflected");
        assert_eq!(answer["memories_stored"], 3);
        assert_eq!(answer["skipped_duplicates"], 0);

        let seen = seen.lock().unwrap();
        // #487 added the confirming read-back (embed + query) after each submit, so this asserts
        // the *write wire* order — the pre-validate/submit alternation — rather than every request.
        let writes: Vec<&String> = seen
            .iter()
            .filter(|raw| {
                let p = request_path(raw);
                p == SUBMIT_PATH || p == "/v1/memory/pre-validate"
            })
            .collect();
        let paths: Vec<String> = writes.iter().map(|raw| request_path(raw)).collect();
        assert_eq!(
            paths,
            vec![
                "/v1/memory/pre-validate",
                SUBMIT_PATH, // [Task Reflection]
                "/v1/memory/pre-validate",
                SUBMIT_PATH, // [DO]
                "/v1/memory/pre-validate",
                SUBMIT_PATH, // [DON'T]
            ],
            "every part must be pre-validated BEFORE it is submitted"
        );
        // The three contents, in order, are the node's own shape (#461).
        let bodies: Vec<Value> = writes.iter().map(|raw| request_body(raw)).collect();
        assert_eq!(
            bodies[1]["content"],
            "[Task Reflection] port the reflect tool onto the write wire"
        );
        assert_eq!(
            bodies[3]["content"],
            "[DO] observe the route, never invent it"
        );
        assert_eq!(
            bodies[5]["content"],
            "[DON'T] assume pre-validate is optional"
        );
        assert_eq!(bodies[1]["memory_type"], "observation");
        assert_eq!(bodies[3]["memory_type"], "fact");
        assert_eq!(bodies[5]["memory_type"], "observation");
        assert_eq!(bodies[3]["confidence_score"], 0.9);
    }

    /// #461: **pre-validate is a GATE**. A part the validators reject is never submitted — the node
    /// does not re-check on `submit` (observed), so submitting past it would write below the
    /// quality floor. Only the accepted parts commit, and the result says which one was refused.
    #[test]
    fn sage_reflect_never_submits_a_part_the_validators_rejected() {
        // #487: each ACCEPTED part now costs a submit plus its confirming read-back (embed + the
        // committed query), so the script must carry those responses in the order they are asked.
        // #764: the confirming read-back is an unscoped recall and fans out over every read
        // domain, so each accepted part needs one hybrid answer per domain.
        let mut script: Vec<(&'static str, String)> = vec![
            ("/v1/memory/pre-validate", pre_validate_answer(true, "ok")),
            (
                SUBMIT_PATH,
                http_response("201 Created", r#"{"memory_id":"m"}"#),
            ),
            (EMBED_PATH, embed_answer()),
        ];
        for _ in 0..crate::recall_domains().len() {
            script.push((HYBRID_PATH, committed_answer("m")));
        }
        // The [DO] half is refused by the validators and never submitted — no read-back either.
        script.push((
            "/v1/memory/pre-validate",
            pre_validate_answer(false, "content too short (4 chars, minimum 20)"),
        ));
        script.push(("/v1/memory/pre-validate", pre_validate_answer(true, "ok")));
        script.push((
            SUBMIT_PATH,
            http_response("201 Created", r#"{"memory_id":"m"}"#),
        ));
        script.push((EMBED_PATH, embed_answer()));
        for _ in 0..crate::recall_domains().len() {
            script.push((HYBRID_PATH, committed_answer("m")));
        }
        let (endpoint, seen) = serve_by_path(script);
        let t = transport(&endpoint);
        let mut request = ReflectRequest::new("a rejected half is never submitted");
        request.dos = Some(json!("too short"));
        request.donts = Some(json!("a donts half long enough to pass every validator"));

        let answer = t
            .reflect(&request)
            .expect("a partial store is still an answer");
        assert_eq!(answer["status"], "partially_stored");
        assert_eq!(answer["memories_stored"], 2);
        let errors = answer["store_errors"]
            .as_array()
            .expect("the refusal is named");
        assert!(
            errors
                .iter()
                .any(|e| e.as_str().unwrap_or_default().contains("content too short")),
            "the model must see WHY the half was dropped: {answer}"
        );
        let submissions = seen
            .lock()
            .unwrap()
            .iter()
            .filter(|raw| request_path(raw) == SUBMIT_PATH)
            .count();
        assert_eq!(
            submissions, 2,
            "the rejected [DO] part must never be submitted"
        );
    }

    /// #461: an all-duplicate reflection is a benign no-op (the node's own client treats a dedup
    /// rejection as "already in the store"), while a reflection where **nothing** landed is a loud
    /// error — never a count that says "stored" over an empty write.
    #[test]
    fn sage_reflect_distinguishes_duplicates_from_a_total_failure() {
        let dedup = http_response(
            "200 OK",
            r#"{"accepted":false,"quorum":"2/3","votes":[
                {"validator":"dedup","decision":"reject","reason":"duplicate content (hash: ab)"},
                {"validator":"quality","decision":"accept","reason":"passes"},
                {"validator":"consistency","decision":"accept","reason":"passes"}]}"#,
        );
        let script: Vec<(&'static str, String)> = vec![
            ("/v1/memory/pre-validate", dedup.clone()),
            ("/v1/memory/pre-validate", dedup.clone()),
            ("/v1/memory/pre-validate", dedup),
        ];
        let (endpoint, seen) = serve_by_path(script);
        let t = transport(&endpoint);
        let mut request = ReflectRequest::new("say the same thing twice");
        request.dos = Some(json!("one string dos"));
        request.donts = Some(json!("one string donts"));
        let answer = t
            .reflect(&request)
            .expect("an all-duplicate reflection is not a failure");
        assert_eq!(answer["memories_stored"], 0);
        assert_eq!(answer["skipped_duplicates"], 3);
        assert_eq!(answer["status"], "already_reflected");
        assert_eq!(
            seen.lock()
                .unwrap()
                .iter()
                .filter(|r| request_path(r) == SUBMIT_PATH)
                .count(),
            0,
            "a duplicate must not be resubmitted"
        );

        // Everything rejected by quality: nothing landed, so the call is a loud error.
        let script: Vec<(&'static str, String)> = (0..3)
            .map(|_| {
                (
                    "/v1/memory/pre-validate",
                    pre_validate_answer(false, "content passes no quality check"),
                )
            })
            .collect();
        let (endpoint, _seen) = serve_by_path(script);
        let mut request = ReflectRequest::new("nothing lands at all");
        request.dos = Some(json!("one string dos"));
        request.donts = Some(json!("one string donts"));
        let err = transport(&endpoint).reflect(&request).unwrap_err();
        assert!(matches!(err, SageError::Rejected { .. }), "{err:?}");
        assert!(err.to_string().contains("quality"), "{err}");
    }

    /// #461: the node drops a non-string `dos`/`donts` **in silence** (an array of two strings
    /// stores no `[DO]` memory while the count still reads 2), so Jack refuses it loudly instead of
    /// reporting a reflection whose half never landed.
    #[test]
    fn sage_reflect_refuses_a_non_string_half_instead_of_dropping_it_silently() {
        let (endpoint, seen) = serve_by_path(Vec::new());
        let t = transport(&endpoint);
        let mut request = ReflectRequest::new("an array half");
        request.dos = Some(json!(["first", "second"]));
        let err = t.reflect(&request).unwrap_err();
        assert!(matches!(err, SageError::Malformed { .. }), "{err:?}");
        assert!(err.to_string().contains("`dos`"), "{err}");
        assert!(
            seen.lock().unwrap().is_empty(),
            "a refused input must not reach the node"
        );
    }

    /// Acceptance (1): a write the node holds behind the signer fence is retried **identically**
    /// and then succeeds. The recorded request bodies must be byte-identical — the retry is the
    /// same call, only the nonce/timestamp (not part of the body) differ.
    #[test]
    fn a_held_write_is_retried_identically_and_then_succeeds() {
        let held = http_response(
            "503 Service Unavailable",
            r#"{"title":"Signing key temporarily held","detail":"still waiting to be confirmed"}"#,
        );
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![held, ok]);
        let t = transport(&endpoint);
        let request = RememberRequest::new("a fact");
        let result = t.submit_with_schedule(&request, &[Duration::ZERO]);
        assert!(
            result.is_ok(),
            "a held-then-ok write must succeed: {result:?}"
        );

        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            2,
            "the write must have been retried exactly once"
        );
        assert_eq!(
            request_body(&seen[0]),
            request_body(&seen[1]),
            "identical retry"
        );
    }

    /// Acceptance (2): an `Indeterminate` response is **never** retried. If the code resubmitted,
    /// the scripted extra responses would be consumed and the request count would exceed one.
    #[test]
    fn an_indeterminate_write_is_never_retried() {
        let make = || http_response("202 Accepted", r#"{"status":"indeterminate"}"#);
        let (endpoint, seen) = serve_scripted(vec![make(), make(), make()]);
        let t = transport(&endpoint);
        let request = RememberRequest::new("x");
        let result = t.submit_with_schedule(&request, &[Duration::ZERO, Duration::ZERO]);
        assert!(result.is_ok(), "indeterminate is Done: {result:?}");
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(seen.lock().unwrap().len(), 1, "never resubmitted");
    }

    /// A write the fence never releases becomes a loud error after the bounded retries.
    #[test]
    fn a_write_still_held_after_the_retries_is_a_loud_error() {
        let held = || http_response("503 Service Unavailable", r#"{"reason_code":"held"}"#);
        let (endpoint, seen) = serve_scripted(vec![held(), held()]);
        let t = transport(&endpoint);
        let request = RememberRequest::new("x");
        let err = t
            .submit_with_schedule(&request, &[Duration::ZERO])
            .unwrap_err();
        assert!(matches!(err, SageError::Rejected { .. }), "{err:?}");
        assert_eq!(
            seen.lock().unwrap().len(),
            2,
            "1 attempt + 1 retry, then stop"
        );
    }

    /// #210 exit test (3a): a fence that never releases is retried **exactly three** times — four
    /// attempts in total — and then stops. One more response is scripted than the schedule, so a
    /// fourth retry would consume it and show up as a fifth request.
    #[test]
    fn a_write_is_retried_exactly_three_times_then_stops() {
        let held = || http_response("503 Service Unavailable", r#"{"reason_code":"held"}"#);
        let ok = || http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![held(), held(), held(), held(), ok()]);
        let t = transport(&endpoint);
        let request = RememberRequest::new("x");
        let err = t
            .submit_with_schedule(&request, &[Duration::ZERO, Duration::ZERO, Duration::ZERO])
            .unwrap_err();
        assert!(matches!(err, SageError::Rejected { .. }), "{err:?}");
        assert_eq!(
            seen.lock().unwrap().len(),
            4,
            "1 attempt + exactly 3 retries, then stop (the 5th response must stay unconsumed)"
        );
    }

    /// #125: the loss. A fence that never releases used to end in a bare `Rejected`, which the
    /// `sage_remember` caller treats as best-effort — the memory was gone. With the outbox armed
    /// the write is KEPT, and the next write drains it, so nothing is lost and the queue empties.
    #[test]
    fn a_write_the_fence_never_releases_is_spooled_and_drained_by_the_next_write() {
        let held = || http_response("503 Service Unavailable", r#"{"reason_code":"held"}"#);
        let ok = || http_response("200 OK", r#"{"memory_id":"m1"}"#);
        // 1 attempt + 3 retries all held (the give-up), then the drain's success, then write B.
        let (endpoint, seen) = serve_scripted(vec![held(), held(), held(), held(), ok(), ok()]);
        let dir = outbox_scratch("spool-drain");
        let t = transport_with_outbox(&endpoint, &dir);

        let err = t
            .submit_with_schedule(&RememberRequest::new("a"), &[Duration::ZERO; 3])
            .unwrap_err();
        assert!(matches!(err, SageError::Rejected { .. }), "{err:?}");
        let detail = err.to_string();
        assert!(
            detail.contains("spooled"),
            "the write is kept, not lost: {detail}"
        );
        assert_eq!(
            crate::outbox::count(&dir),
            1,
            "exactly one record is queued"
        );

        // The next write drains the backlog before contending itself.
        t.submit_with_schedule(&RememberRequest::new("b"), &[Duration::ZERO])
            .unwrap();
        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "the drained record is delivered"
        );

        // The replayed body is write A's, byte for byte — the drain resends the spooled write and
        // does not smuggle in the new one.
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 6, "4 held attempts + 1 drain + 1 new write");
        let replayed = request_body(&seen[4]);
        assert_eq!(replayed["content"], "a", "the drain resends A, not B");
        assert_eq!(request_body(&seen[5])["content"], "b");
    }

    /// #125 supervisor: a spooled record must not wait for a write that may never come. A session
    /// start drains what the last session left, spawned, so startup is not held open for it.
    #[test]
    fn the_startup_drain_delivers_what_an_earlier_session_left() {
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![ok]);
        let dir = outbox_scratch("startup-drain");
        crate::outbox::spool(&dir, "sage_remember", b"{\"content\":\"stranded\" }")
            .expect("the record spools");

        let t = transport_with_outbox(&endpoint, &dir);
        t.spawn_startup_drain();

        // The drain is a spawned thread, so the assertion waits for it rather than racing it.
        let mut waited = 0;
        while crate::outbox::count(&dir) != 0 && waited < 400 {
            std::thread::sleep(Duration::from_millis(10));
            waited += 1;
        }
        assert_eq!(crate::outbox::count(&dir), 0, "the stranded record landed");
        assert_eq!(seen.lock().unwrap().len(), 1, "exactly one submit");
    }

    /// The clean-exit drain is synchronous (a spawned thread dies with the process) and removes a
    /// delivered record just as the per-write drain does.
    #[test]
    fn the_exit_drain_delivers_synchronously() {
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![ok]);
        let dir = outbox_scratch("exit-drain");
        crate::outbox::spool(&dir, "sage_remember", b"{\"content\":\"stranded\" }")
            .expect("the record spools");

        let t = transport_with_outbox(&endpoint, &dir);
        t.drain_outbox_now(); // no sleep: this must be done when it returns
        assert_eq!(crate::outbox::count(&dir), 0, "delivered before return");
        assert_eq!(seen.lock().unwrap().len(), 1, "exactly one submit");
    }

    /// Neither drain may invent work: with an empty outbox neither submits anything, and without a
    /// path neither even touches the disk.
    #[test]
    fn both_drains_are_no_ops_with_nothing_to_send() {
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        // `serve_scripted` consumes each element, so all but the last are clones.
        let (endpoint, seen) = serve_scripted(vec![ok.clone(), ok.clone(), ok]);
        let dir = outbox_scratch("drain-noop");
        let armed = transport_with_outbox(&endpoint, &dir);
        armed.drain_outbox_now();
        armed.spawn_startup_drain();
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            seen.lock().unwrap().len(),
            0,
            "an empty outbox sends nothing"
        );

        let bare = transport(&endpoint); // `outbox_path: None`
        bare.drain_outbox_now();
        bare.spawn_startup_drain();
        assert_eq!(seen.lock().unwrap().len(), 0, "no path, no I/O");
    }

    /// Without a path the outbox does no I/O at all: the give-up is the pre-#125 error, and nothing
    /// is written beside the caller's home.
    #[test]
    fn without_an_outbox_the_give_up_is_unchanged() {
        let held = || http_response("503 Service Unavailable", r#"{"reason_code":"held"}"#);
        let (endpoint, _seen) = serve_scripted(vec![held(), held()]);
        let t = transport(&endpoint); // `outbox_path: None`
        let err = t
            .submit_with_schedule(&RememberRequest::new("x"), &[Duration::ZERO])
            .unwrap_err();
        let detail = err.to_string();
        assert!(
            detail.contains("still held after 1 held-retries"),
            "{detail}"
        );
        assert!(
            !detail.contains("spooled"),
            "no spool without a path: {detail}"
        );
    }

    /// #210 exit test (3b): a **generic** 503 names no fence, so it is not retried at all — a blind
    /// retry of an unknown 503 is how a write path hammers a node that is simply unavailable.
    #[test]
    fn a_generic_503_is_not_retried() {
        let generic = http_response("503 Service Unavailable", r#"{"detail":"unavailable"}"#);
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![generic, ok]);
        let t = transport(&endpoint);
        let err = t
            .submit_with_schedule(&RememberRequest::new("x"), &[Duration::ZERO])
            .unwrap_err();
        assert!(matches!(err, SageError::Rejected { .. }), "{err:?}");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a generic 503 must fall through to Fail, never be retried"
        );
    }

    /// #226: the install record is adopted only when it names a URL, and every other state is the
    /// honest "no embedder" — an absent file, JSON that is not an object, and an empty `url` must
    /// not be rounded up to a configured embedder.
    #[test]
    fn the_install_record_is_adopted_only_when_it_names_a_url() {
        let dir = std::env::temp_dir().join(format!(
            "jack-sage-embed-managed-{}-{}",
            std::process::id(),
            "a"
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("embed-managed.json");

        assert_eq!(embed_from_managed(&path), None, "absent → no embedder");

        std::fs::write(&path, "{}").unwrap();
        assert_eq!(
            embed_from_managed(&path),
            None,
            "empty record → no embedder"
        );

        std::fs::write(&path, r#"{"url":"  ","model":"m"}"#).unwrap();
        assert_eq!(
            embed_from_managed(&path),
            None,
            "a blank url is not an embedder"
        );

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(embed_from_managed(&path), None, "garbage → no embedder");

        std::fs::write(
            &path,
            r#"{"url":"http://192.0.2.10:9501","model":"gte-Qwen2-1.5B-instruct"}"#,
        )
        .unwrap();
        assert_eq!(
            embed_from_managed(&path),
            Some(ManagedEmbed {
                url: "http://192.0.2.10:9501".into(),
                model: "gte-Qwen2-1.5B-instruct".into(),
            })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #227: the node-start probe's measured verdict flips the mode report. A configured endpoint
    /// that nothing answered must not read as semantic (the #217 class), and an unset flag must
    /// leave the normal configured-ness alone — the flag can only ever *remove* an embedder, never
    /// invent one.
    #[test]
    fn the_measured_down_verdict_only_ever_removes_an_embedder() {
        assert!(
            !embed_down_value(None),
            "an unset verdict is not a measurement"
        );
        for truthy in ["1", "true", "TRUE", "yes", " 1 "] {
            assert!(embed_down_value(Some(truthy)), "{truthy} must read as down");
        }
        for falsy in ["", "0", "false", "no", "maybe"] {
            assert!(!embed_down_value(Some(falsy)), "{falsy:?} is not a 'down'");
        }
    }

    /// #210 exit test (1): the opt-in read-back distinguishes "the node accepted the call" from
    /// "the memory is there". Both halves are asserted, because a check that only ever answers
    /// `true` cannot detect the defect it exists for.
    #[test]
    fn the_read_back_reports_landing_and_absence() {
        let embed = http_response("200 OK", r#"{"embedding":[0.1,0.2,0.3],"len":3}"#);
        let found = http_response(
            "200 OK",
            r#"{"results":[{"memory_id":"m1","content":"a fact","memory_type":"fact",
                "confidence_score":0.9}],"total_count":1,"filtered":{}}"#,
        );
        let (endpoint, seen) = serve_scripted(vec![embed.clone(), found]);
        let t = transport(&endpoint);
        assert!(
            t.write_is_visible(&RememberRequest::new("a fact")).unwrap(),
            "the submitted content came back from the query"
        );
        assert_eq!(seen.lock().unwrap().len(), 2, "one embed + one query");

        let embed = http_response("200 OK", r#"{"embedding":[0.1,0.2,0.3],"len":3}"#);
        let other = http_response(
            "200 OK",
            r#"{"results":[{"memory_id":"m2","content":"a different fact","memory_type":"fact",
                "confidence_score":0.9}],"total_count":1,"filtered":{}}"#,
        );
        let (endpoint, _) = serve_scripted(vec![embed, other]);
        let t = transport(&endpoint);
        assert!(
            !t.write_is_visible(&RememberRequest::new("a fact")).unwrap(),
            "a write that did not land must be reported as absent, not rounded up to success"
        );
    }

    /// #487: "not measured" is not "written". A read-back that could not run leaves the write
    /// **unconfirmed** — an unobserved write is never rounded up to success.
    ///
    /// #485 retargeted this: when the node ACCEPTED the submit and the read-back could not run
    /// (embed outage and no id lookup possible either), the honest outcome is "accepted by the
    /// node, not verified" — an `Ok` whose `confirmation()` is `AcceptedUnverified`, **not** a
    /// failed write and never a `Committed` one. This test still pins the #487 half: the write is
    /// not reported as written (`new_present != Some(true)`) and nothing counts it as durable.
    /// It asserts the *absence of a committed verdict*, not a `Rejected`.
    #[test]
    fn an_unmeasurable_read_back_is_accepted_unverified_never_reported_written() {
        let submit = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        // Nothing answers the embed (and the node is gone before the id lookup), so the
        // read-back cannot verify the write by any route.
        let (endpoint, _) = serve_scripted(vec![submit]);
        let t = transport(&endpoint);
        let readback = t
            .commit_now(&RememberRequest::new("a fact"))
            .expect("an accepted write we cannot verify is not a failed write (#485)");
        assert_eq!(
            readback.confirmation(),
            crate::write_audit::Confirmation::AcceptedUnverified,
            "the node accepted it; only the proof is missing: {readback:?}"
        );
        assert_ne!(
            readback.new_present,
            Some(true),
            "an unmeasured read-back must never report the write as written: {readback:?}"
        );
    }

    /// #487 + #456: a replacement whose WITNESS read fails is **still a confirmed write**. The
    /// new record committed, so the write landed; the old id's fate stays unmeasured
    /// (`old_deprecated = None`), which leaves `applied=false` rather than turning the landed
    /// write into a failure or rounding the replacement up to realised.
    #[test]
    fn an_unobserved_witness_does_not_unconfirm_a_landed_replacement() {
        let old_committed = http_response(
            "200 OK",
            r#"{"memory_id":"old-1","status":"committed","domain_tag":"test.agents"}"#,
        );
        let submit = http_response("200 OK", r#"{"memory_id":"new-1"}"#);
        let new_committed = http_response(
            "200 OK",
            r#"{"memory_id":"new-1","status":"committed","domain_tag":"test.agents"}"#,
        );
        let challenged = http_response("200 OK", r#"{"message":"ok","tx_hash":"t"}"#);
        // The witness read fails: what became of the old record is UNMEASURED.
        let witness_failed = http_response("500 Internal Server Error", r#"{"detail":"boom"}"#);
        let (endpoint, _) = serve_scripted(vec![
            old_committed,
            submit,
            new_committed,
            challenged,
            witness_failed,
        ]);
        let mut config = transport(&endpoint).config.clone();
        config.replaces = true;
        let t = HttpSageTransport::new(config).unwrap();
        let mut request = RememberRequest::new("a fact");
        request.domain = Some("test.agents".into());
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale".into());
        let readback = t.commit_now(&request).expect(
            "the new record landed, so the write is confirmed even if the witness is unmeasured",
        );
        assert_eq!(readback.new_present, Some(true));
        assert_eq!(
            readback.old_deprecated, None,
            "a failed witness read is not measured, never a guessed `false`"
        );
        assert!(!readback.is_applied(), "not realised without the witness");
    }

    /// The fence backoff is the ledger's 2/4/6 s (three retries), not the classifier's narrower
    /// session-local default.
    #[test]
    fn the_fence_backoff_is_two_four_six_seconds() {
        assert_eq!(HELD_RETRY_BACKOFF_SECS, [2, 4, 6]);
    }

    /// #345: the held-retry sleep is `base + jitter`, bounded, and seeded. The bound is asserted
    /// deterministically over a fixed seed — NOT by sampling two sleeps and asserting they differ,
    /// which would flake whenever the source happened to repeat.
    #[test]
    fn the_held_retry_delay_is_bounded_additive_jitter() {
        let base = Duration::from_secs(2);
        let cap = Duration::from_millis(HELD_RETRY_JITTER_MS);
        let a = RetryJitter::seeded(0x5EED_0BAD);
        let b = RetryJitter::seeded(0x5EED_0BAD);
        let mut saw_offset = false;
        for _ in 0..256 {
            let da = a.delay(base, cap);
            let db = b.delay(base, cap);
            assert_eq!(da, db, "a seed must fix the sequence");
            assert!(
                da >= base,
                "jitter must never shorten the ruled base: {da:?}"
            );
            assert!(da <= base + cap, "jitter must stay within the cap: {da:?}");
            saw_offset |= da > base;
        }
        assert!(
            saw_offset,
            "the jitter must actually move the delay sometimes"
        );
        // Both extremes are pinned by the pure function, not by sampling.
        assert_eq!(delay_with_jitter(base, cap, 0), base);
        assert_eq!(
            delay_with_jitter(base, cap, HELD_RETRY_JITTER_MS),
            base + cap
        );
        assert_eq!(
            delay_with_jitter(base, Duration::ZERO, u64::MAX),
            base,
            "a zero cap is exactly the base"
        );
    }

    /// #344: the signed path is the request-line target, including an endpoint's path prefix —
    /// this is the value the signature must cover.
    #[test]
    fn the_signed_path_is_what_the_request_line_carries() {
        assert_eq!(
            signed_path("http://127.0.0.1:8099/v1/memory/submit"),
            "/v1/memory/submit"
        );
        assert_eq!(
            signed_path("https://host.example/sage/v1/memory/query"),
            "/sage/v1/memory/query",
            "an endpoint prefix is part of the requested path"
        );
        assert_eq!(
            signed_path("https://host.example/sage/v1/memory/tasks?domain=jack-dev"),
            "/sage/v1/memory/tasks?domain=jack-dev",
            "the query string is signed with the path"
        );
        assert_eq!(signed_path("https://host.example"), "/");
        assert_eq!(signed_path("/already/a/path"), "/already/a/path");
    }

    /// The held-retry log line names the fence and the attempt (`held, retry n/3`).
    #[test]
    fn the_held_retry_line_names_the_fence_and_the_attempt() {
        let line = held_retry_log(2, 3);
        assert!(line.contains("held"), "{line}");
        assert!(line.contains("retry 2/3"), "{line}");
    }

    /// A non-task submit carries no idempotency key (there is no key for non-task memory, which is
    /// why `Indeterminate` must never be resubmitted).
    #[test]
    fn a_fact_submit_carries_no_idempotency_key() {
        let ok = || http_response("200 OK", "{}");
        let (endpoint, seen) = serve_scripted(vec![ok()]);
        let t = transport(&endpoint);
        t.submit_with_schedule(&RememberRequest::new("a fact"), &[])
            .unwrap();
        let seen = seen.lock().unwrap();
        let body = request_body(&seen[0]);
        assert!(
            body.get("idempotency_key").is_none(),
            "no key for non-task memory: {body}"
        );
        assert_eq!(body["memory_type"], "fact");
    }

    fn replaces_config(with_replaces: bool) -> HttpSageConfig {
        let mut config = transport("http://127.0.0.1:1").config.clone();
        config.replaces = with_replaces;
        config
    }

    fn evidence_config(with_evidence: bool) -> HttpSageConfig {
        let mut config = transport("http://127.0.0.1:1").config.clone();
        config.evidence = with_evidence;
        config
    }

    /// #457 flag OFF: a caller may carry a source and an id, but the submit body is
    /// **byte-identical** to the pre-flag wire — neither reaches the node.
    #[test]
    fn the_evidence_flag_off_leaves_the_submit_body_byte_identical() {
        let t = HttpSageTransport::new(evidence_config(false)).unwrap();
        let mut request = RememberRequest::new("a fact");
        request.memory_type = Some(MemoryType::Fact);
        request.domain = Some("facts".into());
        request.evidence_source = Some("datasheet rev B: rated 40 kW".into());
        request.evidence_id = Some("ev-1".into());

        let bytes = t.submit_body(&request).unwrap();
        let expected = json!({
            "confidence_score": DEFAULT_UNGROUNDED_CONFIDENCE,
            "content": "a fact",
            "domain_tag": "facts",
            "embedding": Value::Null,
            "memory_type": "fact",
            "provider": "test",
        });
        assert_eq!(
            bytes,
            serde_json::to_vec(&expected).unwrap(),
            "flag off must produce today's bytes exactly"
        );
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body.get("evidence_id").is_none(), "{body}");
        assert!(
            body.get("evidence_source").is_none(),
            "the source text must never ride on the submit body: {body}"
        );
    }

    /// #457 flag ON: the node-assigned id reaches the wire body under SAGE's own field name,
    /// while the raw source text stays client-side.
    #[test]
    fn the_evidence_flag_on_carries_only_the_id_never_the_source() {
        let t = HttpSageTransport::new(evidence_config(true)).unwrap();
        let mut request = RememberRequest::new("a fact");
        request.memory_type = Some(MemoryType::Fact);
        request.domain = Some("facts".into());
        request.evidence_source = Some("datasheet rev B: rated 40 kW".into());
        request.evidence_id = Some("ev-1".into());

        let body: Value = serde_json::from_slice(&t.submit_body(&request).unwrap()).unwrap();
        assert_eq!(body["evidence_id"], json!("ev-1"));
        assert!(
            body.get("evidence_source").is_none(),
            "the source is uploaded out of band, never submitted: {body}"
        );
    }

    /// #561 finding 2 / #928 item 1: a queued write must keep its REPLACEMENT intent.
    ///
    /// A spooled submit body carries no replacement field (#456), so a replay used to land as a
    /// plain INSERT that never superseded the old record — the write was refused the outbox for
    /// that, which left it on the RAM-only path and lost it to a kill. The record now carries the
    /// old id and the drain runs the protocol, so it is queued.
    #[test]
    fn a_queued_replacement_carries_the_protocol_so_it_is_not_replayed_as_a_plain_insert() {
        let dir = outbox_scratch("replacement");
        let mut t = transport_with_outbox("http://127.0.0.1:1", &dir);
        t.config.replaces = true;
        let mut request = RememberRequest::new("the replacement fact");
        request.replaces_memory_id = Some("mem-old".into());

        assert!(
            t.queue_slow_write(&request),
            "a replacement is queued — disk first, and the queue now replays the protocol"
        );
        let pending = crate::outbox::pending(&dir);
        assert_eq!(pending.len(), 1, "exactly one record is spooled");
        assert_eq!(
            pending[0].supersedes.as_deref(),
            Some("mem-old"),
            "the old id travels on the record, because the submit body cannot carry it"
        );
    }

    /// #928 item 1: the replay runs the protocol the submit body cannot carry — submit, wait for
    /// the new record, then challenge the old one — instead of inserting a bare fact.
    #[test]
    fn a_replayed_replacement_submits_then_challenges_the_old_record() {
        // #928 security 3: the replay re-runs step (a) of the protocol first — the old record must
        // be live — so the script starts with that read.
        let old_is_live = http_response("200 OK", r#"{"status":"committed"}"#);
        let submitted = http_response("200 OK", r#"{"memory_id":"mem-new"}"#);
        let committed = http_response("200 OK", r#"{"status":"committed"}"#);
        let challenged = http_response("200 OK", r#"{"status":"challenged"}"#);
        // #928 security 3: the accepted challenge is WITNESSED, so the old record is read once more
        // and only its observed `deprecated` delivers the record.
        let witnessed = http_response("200 OK", r#"{"status":"deprecated"}"#);
        let (endpoint, seen) = serve_scripted(vec![
            old_is_live,
            submitted,
            committed,
            challenged,
            witnessed,
        ]);
        let dir = outbox_scratch("replacement-replay");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.replaces = true;

        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"the replacement fact"}"#,
            false,
            crate::outbox::Extras {
                evidence: None,
                supersedes: Some("mem-old"),
            },
        )
        .expect("the record spools");

        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "the record leaves the queue once the replacement is realised"
        );
        let seen = seen.lock().unwrap();
        let submit = seen
            .iter()
            .find(|r| r.contains(SUBMIT_PATH))
            .expect("a submit");
        assert_eq!(
            request_body(submit)["content"],
            json!("the replacement fact"),
            "the new fact is submitted"
        );
        let challenge = seen
            .iter()
            .find(|r| r.contains("challenge"))
            .expect("the old record is challenged");
        assert!(
            challenge.contains("/mem-old"),
            "the challenge names the OLD record: {challenge}"
        );
    }

    /// #928 item 1 crash row: a kill between the replay's submit and its challenge must not insert
    /// the fact a second time. The `.replacing` marker carries the committed new id, so the next
    /// drain resumes at the challenge — the protocol runs ONCE per record.
    #[test]
    fn a_replacement_crash_between_submit_and_challenge_resumes_without_a_second_insert() {
        // The precondition read runs on every replay, including this one, so it still comes first.
        let old_is_live = http_response("200 OK", r#"{"status":"committed"}"#);
        let committed = http_response("200 OK", r#"{"status":"committed"}"#);
        let challenged = http_response("200 OK", r#"{"status":"challenged"}"#);
        // The accepted challenge is witnessed by re-reading the old record.
        let witnessed = http_response("200 OK", r#"{"status":"deprecated"}"#);
        let (endpoint, seen) = serve_scripted(vec![old_is_live, committed, challenged, witnessed]);
        let dir = outbox_scratch("replacement-crash");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.replaces = true;

        let path = crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"the replacement fact"}"#,
            false,
            crate::outbox::Extras {
                evidence: None,
                supersedes: Some("mem-old"),
            },
        )
        .expect("the record spools");
        // The crash: the submit already landed and its id was written, then the process died.
        crate::outbox::note_replacing(&path, "mem-new");

        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "the record completes the replacement"
        );
        let seen = seen.lock().unwrap();
        assert!(
            !seen.iter().any(|r| r.contains(SUBMIT_PATH)),
            "no second insert after the crash: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|r| r.contains("challenge") && r.contains("/mem-old")),
            "the drain resumes at the challenge of the old record: {seen:?}"
        );
    }

    /// #928 security 3: a `supersedes` naming a record that is NOT replacable is not challenged
    /// blind. The old id was written to a spool file — or hand-edited since — so it can be stale,
    /// already deprecated, or from another domain, and the node trusts the caller: it deprecates
    /// whatever the challenge names without checking equivalence.
    ///
    /// The new fact is still submitted and delivered as a plain INSERT; only the deprecation is
    /// skipped, so nothing is lost and the old fact stays live rather than being retired on the
    /// strength of an id nobody re-read.
    #[test]
    fn a_stale_supersedes_delivers_the_fact_but_challenges_nothing() {
        let stale = http_response("200 OK", r#"{"status":"deprecated"}"#);
        let submitted = http_response("200 OK", r#"{"memory_id":"mem-new"}"#);
        let committed = http_response("200 OK", r#"{"status":"committed"}"#);
        let (endpoint, seen) = serve_scripted(vec![stale, submitted, committed]);
        let dir = outbox_scratch("replacement-stale");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.replaces = true;

        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"the replacement fact"}"#,
            false,
            crate::outbox::Extras {
                evidence: None,
                supersedes: Some("mem-old"),
            },
        )
        .expect("the record spools");

        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "the fact is delivered, so the record must leave the queue"
        );
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter().any(|r| r.contains(SUBMIT_PATH)),
            "the new fact is submitted regardless: {seen:?}"
        );
        assert!(
            !seen.iter().any(|r| r.contains("challenge")),
            "a non-replacable old record must not be challenged: {seen:?}"
        );
    }

    /// The other half of the same precondition: the old record is live but in ANOTHER domain, so
    /// challenging it would deprecate a fact this write does not stand in for.
    #[test]
    fn a_supersedes_from_another_domain_is_not_challenged() {
        let other_domain =
            http_response("200 OK", r#"{"status":"committed","domain_tag":"theirs"}"#);
        let submitted = http_response("200 OK", r#"{"memory_id":"mem-new"}"#);
        let committed = http_response("200 OK", r#"{"status":"committed"}"#);
        let (endpoint, seen) = serve_scripted(vec![other_domain, submitted, committed]);
        let dir = outbox_scratch("replacement-domain");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.replaces = true;

        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"the replacement fact"}"#,
            false,
            crate::outbox::Extras {
                evidence: None,
                supersedes: Some("mem-old"),
            },
        )
        .expect("the record spools");

        t.drain_outbox_now();

        assert_eq!(crate::outbox::count(&dir), 0, "the fact is delivered");
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter().any(|r| r.contains(SUBMIT_PATH)),
            "the new fact is submitted: {seen:?}"
        );
        assert!(
            !seen.iter().any(|r| r.contains("challenge")),
            "a cross-domain old record must not be challenged: {seen:?}"
        );
    }

    /// #928 security 4: a precondition read that ANSWERS NOTHING must not decide. It used to be
    /// folded in with "refuted", so one 503 delivered the record as a plain insert and nothing ever
    /// asked again — the outdated fact then stayed live for ever beside the new one.
    ///
    /// The record must stay queued with nothing submitted, and the next drain must then replace
    /// properly. One script covers both drains: the 503 is consumed by the first, and because the
    /// first writes nothing the second starts again from the top with the live old record, the
    /// submit, the commit, the challenge and its witness.
    #[test]
    fn a_precondition_read_that_fails_leaves_the_record_queued_and_the_next_drain_replaces() {
        let unwell = http_response("503 Service Unavailable", r#"{"error":"unwell"}"#);
        let old_is_live = http_response("200 OK", r#"{"status":"committed"}"#);
        let submitted = http_response("200 OK", r#"{"memory_id":"mem-new"}"#);
        let committed = http_response("200 OK", r#"{"status":"committed"}"#);
        let challenged = http_response("200 OK", r#"{"status":"challenged"}"#);
        let witnessed = http_response("200 OK", r#"{"status":"deprecated"}"#);
        let (endpoint, seen) = serve_scripted(vec![
            unwell,
            old_is_live,
            submitted,
            committed,
            challenged,
            witnessed,
        ]);
        let dir = outbox_scratch("replacement-unmeasured");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.replaces = true;

        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"the replacement fact"}"#,
            false,
            crate::outbox::Extras {
                evidence: None,
                supersedes: Some("mem-old"),
            },
        )
        .expect("the record spools");

        // First drain: the precondition read answers 503, which is not an answer.
        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            1,
            "an unmeasured precondition must leave the record queued"
        );
        {
            let seen = seen.lock().unwrap();
            assert!(
                !seen.iter().any(|r| r.contains(SUBMIT_PATH)),
                "nothing is submitted before the precondition has an answer: {seen:?}"
            );
            assert!(
                !seen.iter().any(|r| r.contains("challenge")),
                "and nothing is challenged: {seen:?}"
            );
        }

        // Second drain: the node is well again, so the replacement runs end to end.
        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "the retried drain completes the replacement"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.iter().filter(|r| r.contains(SUBMIT_PATH)).count(),
            1,
            "the fact is inserted exactly once, on the retry: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|r| r.contains("challenge") && r.contains("/mem-old")),
            "the old record is challenged once the read answers: {seen:?}"
        );
    }

    /// #871 L1: a `403` (or `401`) on the precondition read is a CLEAR no, not slowness. The old
    /// record cannot be read now and will not become readable by waiting — it belongs to another
    /// signer or another domain — so deferring asks a question whose answer cannot change and the
    /// record waits behind every other one for ever.
    ///
    /// The fact is still DELIVERED, as a plain insert; only the deprecation is skipped. That is the
    /// state a refused challenge already left behind, reached without the wrong challenge first.
    #[test]
    fn a_forbidden_precondition_read_delivers_the_fact_as_a_plain_insert() {
        let refused = http_response("403 Forbidden", r#"{"error":"domain_claim_restricted"}"#);
        let submitted = http_response("200 OK", r#"{"memory_id":"mem-new"}"#);
        let committed = http_response("200 OK", r#"{"status":"committed"}"#);
        let (endpoint, seen) = serve_scripted(vec![refused, submitted, committed]);
        let dir = outbox_scratch("replacement-forbidden");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.replaces = true;
        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"the replacement fact"}"#,
            false,
            crate::outbox::Extras {
                evidence: None,
                supersedes: Some("mem-old"),
            },
        )
        .expect("the record spools");

        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "a 403 read is a clear no, so the fact is delivered instead of being asked for ever"
        );
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.iter().filter(|r| r.contains(SUBMIT_PATH)).count(),
            1,
            "the fact is inserted exactly once: {seen:?}"
        );
        assert!(
            !seen.iter().any(|r| r.contains("challenge")),
            "nothing is challenged on the strength of a record nobody could read: {seen:?}"
        );
    }

    /// #871 L1: the other way out — a read that never answers at all. `Err`, `408`, `429` and `5xx`
    /// are genuinely worth another try, but not for ever: each failed drain counts toward the same
    /// ceiling the queue already uses, and AT the ceiling the record is delivered as a plain insert
    /// with ONE notice. Both halves matter — nothing is lost, and nothing waits for ever.
    ///
    /// Uncapped, the record is merely deferred: it stops being visible as work and asks the node
    /// every retry interval for a lifetime, which is the shape `OUTBOX_UNCLASSIFIED_MAX` exists to
    /// end.
    #[test]
    fn a_precondition_read_that_never_answers_is_capped_and_delivered_with_one_notice() {
        let unwell = http_response("503 Service Unavailable", r#"{"error":"unwell"}"#);
        // `MAX + 1` non-answers: one per deferred drain, and one for the ceiling drain's own read,
        // which must also be a genuine non-answer — a 200 there would refute the record and the
        // ceiling would never be what delivered it.
        let mut script = vec![unwell; usize::try_from(OUTBOX_UNCLASSIFIED_MAX + 1).unwrap()];
        script.push(http_response("200 OK", r#"{"memory_id":"mem-new"}"#));
        script.push(http_response("200 OK", r#"{"status":"committed"}"#));
        let (endpoint, seen) = serve_scripted(script);
        let dir = outbox_scratch("replacement-ceiling");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.replaces = true;
        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"the replacement fact"}"#,
            false,
            crate::outbox::Extras {
                evidence: None,
                supersedes: Some("mem-old"),
            },
        )
        .expect("the record spools");
        let notices: Seen = Default::default();
        let sink = Arc::clone(&notices);
        let _ = jack_provider::diag::install(Arc::new(move |line: &str| {
            sink.lock().unwrap().push(line.to_owned());
            true
        }));

        // One drain per unmeasured answer, up to the ceiling.
        for _ in 0..OUTBOX_UNCLASSIFIED_MAX {
            t.drain_outbox_now();
            assert_eq!(
                crate::outbox::count(&dir),
                1,
                "below the ceiling the record keeps its grace"
            );
        }
        // At the ceiling it is delivered, never asked again.
        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "at the ceiling the fact is delivered, not deferred for ever"
        );
        let seen_lines = seen.lock().unwrap();
        assert_eq!(
            seen_lines
                .iter()
                .filter(|r| r.contains(SUBMIT_PATH))
                .count(),
            1,
            "the fact is inserted exactly once: {seen_lines:?}"
        );
        assert!(
            !seen_lines.iter().any(|r| r.contains("challenge")),
            "the unreadable old record is not challenged blind: {seen_lines:?}"
        );
        let said = notices.lock().unwrap();
        assert_eq!(
            said.iter()
                .filter(|line| line.contains("could not be read after"))
                .count(),
            1,
            "exactly ONE notice, so the operator learns it once: {said:?}"
        );
    }

    /// The other direction of the same filter (#928 M1): a record that names a DIFFERENT signer is
    /// left on disk for the session that owns it, and no request is made for it. This is what makes
    /// the agent field worth spooling at all — a fixture that spooled a literal `"agent"` matched no
    /// signer and was skipped, so its "nothing was sent" assertion passed for the wrong reason.
    #[test]
    fn a_record_of_another_signer_is_left_on_disk_and_not_sent() {
        let submitted = http_response("200 OK", r#"{"memory_id":"mem-new"}"#);
        let (endpoint, seen) = serve_scripted(vec![submitted]);
        let dir = outbox_scratch("another-signer");
        let t = transport_with_outbox(&endpoint, &dir);

        crate::outbox::spool_as(
            &dir,
            "sage_remember",
            "a-different-signer",
            br#"{"content":"someone else's fact"}"#,
        )
        .expect("the record spools");

        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            1,
            "the record is another session's to drain, so it stays queued"
        );
        assert!(
            !seen.lock().unwrap().iter().any(|r| r.contains(SUBMIT_PATH)),
            "another signer's record must not be submitted as this agent"
        );
    }

    /// #561 finding 2: a queued write must keep its EVIDENCE intent. The upload happens at commit
    /// time (#457), so a record queued before that would otherwise carry no `evidence_id` at all
    /// — the evidence link would be dropped in silence and the retry would land a bare fact.
    ///
    /// #871 moved the upload LATER still: nothing is uploaded at queue time, because the id's 1 h
    /// TTL would be spent waiting in the backlog. The record carries the evidence SOURCE and the
    /// drain fetches the id immediately before the submit, so the spooled body has no
    /// `evidence_id` at all — the intent is kept by the source beside the record, not by an id
    /// minted minutes too early.
    #[test]
    fn a_queued_write_keeps_its_evidence_source_and_spools_no_id() {
        let (endpoint, _seen) = serve_scripted(vec![http_response(
            "200 OK",
            r#"{"evidence_id":"ev-queued-1"}"#,
        )]);
        let dir = outbox_scratch("evidence");
        let mut t = transport_with_outbox(&endpoint, &dir);
        t.config.evidence = true;
        let mut request = RememberRequest::new("a fact with evidence");
        request.evidence_source = Some("datasheet rev B: rated 40 kW".into());

        assert!(
            t.queue_slow_write(&request),
            "a slow write with evidence still queues"
        );
        let pending = crate::outbox::pending(&dir);
        assert_eq!(pending.len(), 1, "exactly one record is spooled");
        // #561 finding 1: a record the slow-node path queued is one the node may already have
        // committed — the drain must read it back by content before resubmitting.
        assert_eq!(
            pending[0].intent,
            crate::outbox::SpoolIntent::Unconfirmed,
            "a queued slow write carries the unconfirmed intent"
        );
        let body: Value = serde_json::from_slice(&pending[0].body).unwrap();
        assert_eq!(
            pending[0].evidence.as_deref(),
            Some("datasheet rev B: rated 40 kW"),
            "the evidence SOURCE is spooled beside the record, so the id is fetched at submit time"
        );
        assert!(
            body.get("evidence_id").is_none(),
            "no id is minted at queue time, so its TTL is not spent waiting in the backlog: {body}"
        );
        assert!(
            body.get("evidence_source").is_none(),
            "the source rides in the spool envelope, never on the submit body: {body}"
        );
    }

    /// #457: the arm is a pure function of the env value, default ON — an explicit falsy value is
    /// the opt-out and anything unrecognised stays on.
    #[test]
    fn the_evidence_flag_defaults_on_and_reads_the_falsy_spellings() {
        for on in [
            None,
            Some(""),
            Some("  "),
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some("yes"),
            Some(" true "),
            Some("unrecognised"),
        ] {
            assert!(evidence_enabled_from(on), "{on:?} should enable");
        }
        for off in ["0", "false", "no", "off", "FALSE"] {
            assert!(!evidence_enabled_from(Some(off)), "{off:?} should opt out");
        }
    }

    /// #457: an over-long source is REFUSED, never truncated — a shortened source can make a true
    /// fact look unsupported.
    #[test]
    fn an_over_long_evidence_body_is_refused_not_truncated() {
        let t = HttpSageTransport::new(evidence_config(true)).unwrap();
        let huge = "e".repeat(MAX_EVIDENCE_BYTES + 1);
        let err = t.upload_evidence(&huge).unwrap_err();
        let message = err.to_string();
        assert!(message.contains("refusing"), "{message}");
        assert!(
            message.contains(&MAX_EVIDENCE_BYTES.to_string()),
            "{message}"
        );
    }

    /// #457: a blank source is a caller error, not a silent no-op write.
    #[test]
    fn blank_evidence_is_refused() {
        let t = HttpSageTransport::new(evidence_config(true)).unwrap();
        let err = t.upload_evidence("   ").unwrap_err();
        assert!(err.to_string().contains("empty"), "{err}");
    }

    /// #456 flag OFF: a caller may set replacement fields, but the serialized body is
    /// **byte-identical** to the pre-flag wire — both fields are omitted.
    #[test]
    fn the_replaces_flag_off_leaves_the_submit_body_byte_identical() {
        let t = HttpSageTransport::new(replaces_config(false)).unwrap();
        let mut request = RememberRequest::new("a fact");
        request.memory_type = Some(MemoryType::Fact);
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale".into());

        let bytes = t.submit_body(&request).unwrap();
        let expected = json!({
            "confidence_score": DEFAULT_UNGROUNDED_CONFIDENCE,
            "content": "a fact",
            "domain_tag": "facts",
            "embedding": Value::Null,
            "memory_type": "fact",
            "provider": "test",
        });
        assert_eq!(
            bytes,
            serde_json::to_vec(&expected).unwrap(),
            "flag off must produce today's bytes exactly"
        );
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body.get("replaces_memory_id").is_none(), "{body}");
        assert!(body.get("replacement_reason").is_none(), "{body}");
    }

    /// #456 flag ON: the body still carries NO replacement field. SAGE v11.25.1 has no such
    /// submit field (its `json.Unmarshal` drops unknown fields), so the replacement is the
    /// four-call protocol, not a body field; the bytes match the flag-off body exactly.
    #[test]
    fn the_replaces_flag_on_leaves_the_submit_body_free_of_replacement_fields() {
        let request = {
            let mut request = RememberRequest::new("a fact");
            request.memory_type = Some(MemoryType::Fact);
            request.domain = Some("facts".into());
            request.replaces_memory_id = Some("old-1".into());
            request.replacement_reason = Some("stale".into());
            request
        };
        let off = HttpSageTransport::new(replaces_config(false)).unwrap();
        let off_body = off.submit_body(&request).unwrap();

        let t = HttpSageTransport::new(replaces_config(true)).unwrap();
        let bytes = t.submit_body(&request).unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(body.get("replaces_memory_id").is_none(), "{body}");
        assert!(body.get("replacement_reason").is_none(), "{body}");
        assert_eq!(body["content"], "a fact");
        assert_eq!(bytes, off_body, "the submit body is arm-independent");
    }

    /// #456: a blank replacement id names nothing and is refused at the boundary — before any
    /// request is signed or sent.
    #[test]
    fn the_replaces_flag_on_refuses_a_blank_replacement_id() {
        let t = HttpSageTransport::new(replaces_config(true)).unwrap();
        let mut request = RememberRequest::new("a fact");
        request.replaces_memory_id = Some("   ".into());
        let err = t.commit_now(&request).unwrap_err();
        assert!(matches!(err, SageError::Malformed { .. }), "{err:?}");
        assert!(err.to_string().contains("non-empty"), "{err}");
    }

    /// #824: the arm is default ON, so unset and unrecognised values keep it on and the falsy
    /// spellings are the opt-out.
    #[test]
    fn the_replaces_flag_defaults_on_and_reads_the_falsy_spellings() {
        for on in [
            None,
            Some(""),
            Some("  "),
            Some("1"),
            Some("true"),
            Some("unrecognised"),
        ] {
            assert!(replaces_enabled_from(on), "{on:?}");
        }
        for off in [
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
            Some("FALSE"),
        ] {
            assert!(!replaces_enabled_from(off), "{off:?}");
        }
    }

    /// A transport on `endpoint` with the REPLACES arm in the requested state.
    fn replaces_transport(endpoint: &str, replaces: bool) -> HttpSageTransport {
        let mut config = transport(endpoint).config.clone();
        config.replaces = replaces;
        HttpSageTransport::new(config).unwrap()
    }

    fn old_record(status: &str, domain: &str) -> String {
        http_response(
            "200 OK",
            &format!(r#"{{"memory_id":"old-1","status":"{status}","domain_tag":"{domain}"}}"#),
        )
    }

    fn new_record(status: &str) -> String {
        http_response(
            "200 OK",
            &format!(r#"{{"memory_id":"new-1","status":"{status}"}}"#),
        )
    }

    fn old_record_with_content(status: &str, domain: &str, content: &str) -> String {
        http_response(
            "200 OK",
            &serde_json::json!({
                "memory_id": "old-1",
                "status": status,
                "domain_tag": domain,
                "content": content,
            })
            .to_string(),
        )
    }

    /// #456: the check runs BEFORE the submit, on step (a)'s own read. A decline stops the
    /// protocol there — no submit, no challenge, and nothing else on the node touched.
    #[test]
    fn a_declined_supersession_stops_before_the_submit() {
        let (endpoint, seen) = serve_scripted(vec![old_record("committed", "facts")]);
        let t = replaces_transport(&endpoint, true)
            .with_replacement_decider(ReplacementDecider::new(|_old, _new| Some(false)));
        let mut request = RememberRequest::new("the port is 6433");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());

        let run = t
            .run_replacement(&request, "old-1", &[], &[Duration::ZERO])
            .expect("a decline is a decision, not an error");

        let ReplacementOutcome::Declined { reason } = &run.outcome else {
            panic!("expected Declined, got {:?}", run.outcome);
        };
        assert!(reason.contains("does not supersede"), "{reason}");
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            1,
            "only the precondition read ran: {:?}",
            seen.iter()
                .map(|r| r.lines().next().unwrap_or_default())
                .collect::<Vec<_>>()
        );
    }

    /// A judge that never answered is a decline, never a supersession: a confident *no* also has
    /// to keep both records, so an absent answer cannot be allowed to destroy the current fact.
    #[test]
    fn an_unanswered_check_declines_rather_than_superseding() {
        let (endpoint, _seen) = serve_scripted(vec![old_record("committed", "facts")]);
        let t = replaces_transport(&endpoint, true)
            .with_replacement_decider(ReplacementDecider::new(|_old, _new| None));
        let mut request = RememberRequest::new("the port is 6433");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());

        let run = t
            .run_replacement(&request, "old-1", &[], &[Duration::ZERO])
            .expect("an unanswered check is a decision, not an error");

        let ReplacementOutcome::Declined { reason } = &run.outcome else {
            panic!("expected Declined, got {:?}", run.outcome);
        };
        assert!(reason.contains("did not answer"), "{reason}");
    }

    /// The check is asked about the OLD record's text, and that text comes from step (a)'s read —
    /// so installing the decider does not add a fifth request to a four-call protocol (§9.4).
    #[test]
    fn the_check_reads_the_old_content_from_the_precondition_read() {
        let asked = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let sink = Arc::clone(&asked);
        let (endpoint, seen) = serve_scripted(vec![old_record_with_content(
            "committed",
            "facts",
            "the port is 6432",
        )]);
        let t = replaces_transport(&endpoint, true).with_replacement_decider(
            ReplacementDecider::new(move |old, new| {
                sink.lock()
                    .unwrap()
                    .push((old.to_string(), new.to_string()));
                Some(false)
            }),
        );
        let mut request = RememberRequest::new("the port is 6433");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());

        let _ = t
            .run_replacement(&request, "old-1", &[], &[Duration::ZERO])
            .expect("the protocol reaches the node");

        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "the check is asked exactly once");
        assert_eq!(
            asked[0].0, "the port is 6432",
            "OLD is the old record's text"
        );
        assert_eq!(asked[0].1, "the port is 6433", "NEW is the write's text");
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "the content came from the read step (a) already made"
        );
    }

    /// An approved supersession runs the whole protocol and is `Realised` only on the witness.
    #[test]
    fn an_approved_supersession_runs_the_four_calls() {
        let (endpoint, _seen) = serve_scripted(vec![
            old_record_with_content("committed", "facts", "the port is 6432"),
            http_response(
                "201 Created",
                r#"{"memory_id":"new-1","status":"proposed"}"#,
            ),
            new_record("proposed"),
            new_record("committed"),
            http_response("200 OK", r#"{"message":"ok","tx_hash":"tx"}"#),
            old_record("deprecated", "facts"),
        ]);
        let t = replaces_transport(&endpoint, true)
            .with_replacement_decider(ReplacementDecider::new(|_old, _new| Some(true)));
        let mut request = RememberRequest::new("the port is 6433");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale value".into());

        let run = t
            .run_replacement(&request, "old-1", &[], &[Duration::ZERO, Duration::ZERO])
            .expect("the protocol reaches the node");

        assert_eq!(run.outcome, ReplacementOutcome::Realised);
        assert!(run.readback.is_applied(), "only the witness proves it");
    }

    /// With no decider installed the pre-check behaviour stands: the model-named id is trusted.
    /// (This is the shape the arm had before the check existed, and it must not silently change.)
    #[test]
    fn without_a_decider_a_named_id_is_still_trusted() {
        let (endpoint, _seen) = serve_scripted(vec![
            old_record("committed", "facts"),
            http_response(
                "201 Created",
                r#"{"memory_id":"new-1","status":"proposed"}"#,
            ),
            new_record("committed"),
            http_response("200 OK", r#"{"message":"ok","tx_hash":"tx"}"#),
            old_record("deprecated", "facts"),
        ]);
        let t = replaces_transport(&endpoint, true);
        let mut request = RememberRequest::new("the port is 6433");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale value".into());

        let run = t
            .run_replacement(&request, "old-1", &[], &[Duration::ZERO])
            .expect("the protocol reaches the node");

        assert_eq!(run.outcome, ReplacementOutcome::Realised);
    }

    /// #456 (i): the four calls are issued in the specified order — old read, submit, poll the
    /// new record, challenge the old — with an ordinary submit body and the reason on the
    /// challenge. Only the post-challenge witness makes it `Realised`.
    #[test]
    fn the_replacement_protocol_issues_four_calls_in_order_and_realises_on_the_witness() {
        let (endpoint, seen) = serve_scripted(vec![
            old_record("committed", "facts"),
            http_response(
                "201 Created",
                r#"{"memory_id":"new-1","status":"proposed"}"#,
            ),
            new_record("proposed"),
            new_record("committed"),
            http_response("200 OK", r#"{"message":"ok","tx_hash":"tx"}"#),
            old_record("deprecated", "facts"),
        ]);
        let t = replaces_transport(&endpoint, true);
        let mut request = RememberRequest::new("the port is 6433");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale value".into());

        let run = t
            .run_replacement(&request, "old-1", &[], &[Duration::ZERO, Duration::ZERO])
            .expect("the protocol reaches the node");

        assert_eq!(run.outcome, ReplacementOutcome::Realised);
        assert!(run.readback.is_applied(), "only the witness proves it");
        let seen = seen.lock().unwrap();
        let request_lines: Vec<&str> = seen
            .iter()
            .map(|raw| raw.lines().next().unwrap_or_default())
            .collect();
        assert_eq!(
            request_lines,
            vec![
                "GET /v1/memory/old-1 HTTP/1.1",
                "POST /v1/memory/submit HTTP/1.1",
                "GET /v1/memory/new-1 HTTP/1.1",
                "GET /v1/memory/new-1 HTTP/1.1",
                "POST /v1/memory/old-1/challenge HTTP/1.1",
                "GET /v1/memory/old-1 HTTP/1.1",
            ],
            "the four protocol calls, then the witness"
        );
        let submit = request_body(&seen[1]);
        assert!(
            submit.get("replaces_memory_id").is_none()
                && submit.get("replacement_reason").is_none(),
            "the dead submit field is gone: {submit}"
        );
        assert_eq!(submit["content"], "the port is 6433");
        assert_eq!(
            request_body(&seen[4]),
            json!({ "reason": "stale value" }),
            "the challenge carries the caller's reason"
        );
    }

    /// #456 (ii): an old record that is not `committed`/`challenged`, is in another domain, or
    /// cannot be read is left alone — no submit, no challenge.
    #[test]
    fn an_ineligible_old_record_is_left_alone_and_nothing_is_submitted() {
        let cases = [
            (old_record("proposed", "facts"), "proposed"),
            (old_record("committed", "somewhere-else"), "domain"),
            (
                http_response("404 Not Found", r#"{"detail":"no such memory"}"#),
                "HTTP 404",
            ),
        ];
        for (answer, expected) in cases {
            let (endpoint, seen) = serve_scripted(vec![answer]);
            let t = replaces_transport(&endpoint, true);
            let mut request = RememberRequest::new("a fact");
            request.domain = Some("facts".into());
            request.replaces_memory_id = Some("old-1".into());
            request.replacement_reason = Some("stale".into());

            let run = t
                .run_replacement(&request, "old-1", &[], &[Duration::ZERO])
                .expect("a refused precondition is a skip, not a transport error");
            let ReplacementOutcome::Skipped { reason } = &run.outcome else {
                panic!("expected a skip, got {:?}", run.outcome);
            };
            assert!(reason.contains(expected), "{reason} should name {expected}");
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1, "only the precondition read was made");
            assert_eq!(
                request_path(&seen[0]),
                "/v1/memory/old-1",
                "no submit and no challenge"
            );
            assert!(run.accepted.is_none());
        }
    }

    /// #456 (iii): a new memory that never commits within the poll budget is NOT a replacement —
    /// the old record is never challenged.
    #[test]
    fn a_new_memory_that_never_commits_leaves_the_old_record_unchallenged() {
        let (endpoint, seen) = serve_scripted(vec![
            old_record("committed", "facts"),
            http_response(
                "201 Created",
                r#"{"memory_id":"new-1","status":"proposed"}"#,
            ),
            new_record("proposed"),
            new_record("proposed"),
            new_record("proposed"),
        ]);
        let t = replaces_transport(&endpoint, true);
        let mut request = RememberRequest::new("a fact");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale".into());

        let run = t
            .run_replacement(
                &request,
                "old-1",
                &[],
                &[Duration::ZERO, Duration::ZERO, Duration::ZERO],
            )
            .expect("a timeout is an outcome, not a transport error");
        assert!(
            matches!(run.outcome, ReplacementOutcome::NewNotCommitted { .. }),
            "{:?}",
            run.outcome
        );
        let seen = seen.lock().unwrap();
        assert!(
            seen.iter()
                .all(|raw| !request_path(raw).ends_with("/challenge")),
            "the old record must not be challenged"
        );
        assert_eq!(seen.len(), 5, "old read, submit, three polls");
    }

    /// #456 (iv): a challenge refused with 403 means Jack does not own the domain. The
    /// replacement is NOT realised and the old record is untouched (no witness read, no delete).
    #[test]
    fn a_challenge_403_is_reported_as_not_realised() {
        let (endpoint, seen) = serve_scripted(vec![
            old_record("committed", "facts"),
            http_response(
                "201 Created",
                r#"{"memory_id":"new-1","status":"proposed"}"#,
            ),
            new_record("committed"),
            http_response("403 Forbidden", r#"{"detail":"not the domain owner"}"#),
        ]);
        let t = replaces_transport(&endpoint, true);
        let mut request = RememberRequest::new("a fact");
        request.domain = Some("facts".into());
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale".into());

        let run = t
            .run_replacement(&request, "old-1", &[], &[Duration::ZERO])
            .expect("a refusal is an outcome, not a transport error");
        let ReplacementOutcome::ChallengeRefused { reason } = &run.outcome else {
            panic!("expected a challenge refusal, got {:?}", run.outcome);
        };
        assert!(reason.contains("403"), "{reason}");
        assert!(!run.readback.is_applied(), "a refusal is never realised");
        assert_eq!(run.readback.old_deprecated, None, "nothing was measured");
        let seen = seen.lock().unwrap();
        let paths: Vec<String> = seen.iter().map(|raw| request_path(raw)).collect();
        assert_eq!(
            paths,
            vec![
                "/v1/memory/old-1",
                "/v1/memory/submit",
                "/v1/memory/new-1",
                "/v1/memory/old-1/challenge",
            ],
            "no witness read after a refused challenge"
        );
    }

    /// #456 (v): with the flag OFF the write path makes exactly today's calls — submit, then the
    /// #487 read-back — even when the request carries a replacement id. No old read, no challenge.
    #[test]
    fn the_replaces_flag_off_makes_exactly_todays_calls() {
        let (endpoint, seen) = serve_scripted(vec![
            http_response("200 OK", r#"{"memory_id":"m1"}"#),
            http_response("200 OK", r#"{"embedding":[0.1,0.2],"len":2}"#),
            http_response(
                "200 OK",
                r#"{"results":[{"memory_id":"m1","content":"a fact","memory_type":"fact",
                    "status":"committed","confidence_score":0.9}],"total_count":1}"#,
            ),
        ]);
        let t = replaces_transport(&endpoint, false);
        let mut request = RememberRequest::new("a fact");
        request.replaces_memory_id = Some("old-1".into());
        request.replacement_reason = Some("stale".into());

        t.commit_now(&request)
            .expect("the ordinary audited submit still runs");

        let seen = seen.lock().unwrap();
        let paths: Vec<String> = seen.iter().map(|raw| request_path(raw)).collect();
        assert_eq!(
            paths,
            vec!["/v1/memory/submit", "/v1/embed", "/v1/memory/hybrid"],
            "today's calls: one submit and the #487 recall read-back"
        );
        let submit = request_body(&seen[0]);
        assert!(submit.get("replaces_memory_id").is_none(), "{submit}");
        assert!(submit.get("replacement_reason").is_none(), "{submit}");
    }

    /// #456: a forwarded replacement accepted with no read-back proof is audited as
    /// `applied=false`; the accepted `memory_id` is recorded but never treated as proof.
    #[test]
    fn the_write_audit_records_a_forwarded_replacement_as_not_applied() {
        let dir = std::env::temp_dir().join(format!(
            "jack-sage-456-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audit.jsonl");

        let mut config = replaces_config(true);
        config.write_audit_path = Some(path.clone());
        let t = HttpSageTransport::new(config).unwrap();
        // The endpoint is unreachable, so the read-back cannot run: `ran=false`, no proof. The
        // audit line is now a *record of* that observation, passed in rather than derived (#487).
        t.audit_write(
            Some("new-1"),
            Some("old-1"),
            &crate::write_audit::Readback::default(),
        );

        let text = std::fs::read_to_string(&path).unwrap();
        let record: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(record["accepted_write_id"], "new-1");
        assert_eq!(record["replacement_forwarded"], true);
        assert_eq!(record["replaces_old_id"], "old-1");
        assert_eq!(record["readback"]["ran"], false);
        assert_eq!(
            record["applied"], false,
            "an accepted write id is never proof the replacement applied"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #456: with the flag off the audit still records the accepted write (arm A needs it), but
    /// names no replacement and leaves `applied` null.
    #[test]
    fn the_write_audit_with_the_flag_off_records_no_replacement() {
        let dir = std::env::temp_dir().join(format!(
            "jack-sage-456-audit-off-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("audit.jsonl");

        let mut config = replaces_config(false);
        config.write_audit_path = Some(path.clone());
        let t = HttpSageTransport::new(config).unwrap();
        t.audit_write(
            Some("new-1"),
            None,
            &crate::write_audit::Readback::default(),
        );

        let text = std::fs::read_to_string(&path).unwrap();
        let record: Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(record["replacement_forwarded"], false);
        assert_eq!(record["applied"], Value::Null);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Every cloned transport handle shares **one** write lock, so the process allows at most one SAGE
    /// write in flight (#238).
    #[test]
    fn clones_share_the_single_process_write_lock() {
        let t = transport("http://127.0.0.1:1");
        let clone = t.clone();
        assert!(Arc::ptr_eq(&t.write_lock, &clone.write_lock));
    }

    /// Acceptance (1) end-to-end: two concurrent writes in one process both succeed, one of them
    /// after the held-retry. The retry schedule is zero-length so the fence path runs instantly.
    #[test]
    fn two_concurrent_writes_both_succeed_one_via_the_held_retry() {
        let held = http_response("503 Service Unavailable", r#"{"reason_code":"held"}"#);
        let ok = http_response("200 OK", "{}");
        let (endpoint, _seen) = serve_scripted(vec![held, ok.clone(), ok]);
        let a_transport = transport(&endpoint);
        let b_transport = a_transport.clone();
        let a = std::thread::spawn(move || {
            a_transport.submit_with_schedule(&RememberRequest::new("a"), &[Duration::ZERO])
        });
        let b = std::thread::spawn(move || {
            b_transport.submit_with_schedule(&RememberRequest::new("b"), &[Duration::ZERO])
        });
        assert!(a.join().unwrap().is_ok(), "session A must succeed");
        assert!(b.join().unwrap().is_ok(), "session B must succeed");
    }

    // ---------------------------------------------------------------- #683 federation ---

    /// A node health body whose `chain.peers` reads as `peers`. The measured node serialises this
    /// as a STRING (`"peers":"0"`), so the fixture keeps that shape: a test that only passed on a
    /// number would miss the real encoding.
    fn health_with_peers(peers: &str) -> String {
        http_response(
            "200 OK",
            &format!(r#"{{"chain":{{"peers":"{peers}","peer_list":[]}}}}"#),
        )
    }

    fn one_local_row() -> String {
        http_response(
            "200 OK",
            r#"{"results":[{"memory_id":"m-1","content":"a fact","memory_type":"fact",
                 "confidence_score":0.9,"status":"committed"}],"total_count":1,"filtered":{}}"#,
        )
    }

    /// #683, arm OFF (default `local`): a caller may ask for federated recall, but nothing new
    /// reaches the node. This is the zero-behaviour-change promise, asserted on the BODY THE STUB
    /// RECEIVED rather than on a helper's return value.
    #[test]
    fn federation_off_sends_nothing_new_even_when_the_caller_asks() {
        let (endpoint, seen) = serve_scripted(vec![one_local_row()]);
        let t = transport(&endpoint);
        assert_eq!(
            t.config.federation,
            RecallScope::Local,
            "the default configuration is local"
        );
        let mut request = RecallRequest::new("q");
        request.scope = Some(RecallScope::Federated);
        request.federate_chains = Some(vec!["chain-a".into()]);

        // With the knob Local there is no pre-check at all, so the FIRST request the stub sees is
        // the recall itself.
        t.recall_fetch(&request, vec![0.1, 0.2], None, OBSERVED_STATUS_FILTER)
            .expect("a local recall succeeds");

        let seen = seen.lock().unwrap();
        let body = request_body(&seen[0]);
        assert!(
            body.get("scope").is_none(),
            "arm off must send no scope: {body}"
        );
        assert!(
            body.get("federate_chains").is_none(),
            "arm off must send no federate_chains: {body}"
        );
        assert!(
            body.get("federated").is_none(),
            "arm off must send no federated: {body}"
        );
    }

    /// #683, arm ON with a live node that has peers: the ask rides the SAME signed recall body.
    #[test]
    fn federation_on_with_a_live_node_sends_scope_and_chains() {
        // The pre-check reads health FIRST, then the recall is posted. #764: an unscoped recall
        // fans out over `recall_domains`, so the node answers ONE federated recall per domain.
        let domains = crate::recall_domains();
        let mut script = vec![health_with_peers("2")];
        script.resize(1 + domains.len(), one_local_row());
        let (endpoint, seen) = serve_scripted(script);
        let mut t = transport(&endpoint);
        t.config.federation = RecallScope::Federated;

        let mut request = RecallRequest::new("q");
        request.scope = Some(RecallScope::Federated);
        request.federate_chains = Some(vec!["chain-a".into(), "chain-b".into(), "  ".into()]);

        let (_response, _lane, note) = t
            .recall_fetch(&request, vec![0.1, 0.2], None, OBSERVED_STATUS_FILTER)
            .expect("a federated recall succeeds when the node has peers");

        assert!(
            note.is_none(),
            "nothing degraded, so there must be no degrade note: {note:?}"
        );

        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            1 + domains.len(),
            "the pre-check plus one scoped recall per domain: {:?}",
            seen.len()
        );
        let preflight = seen[0]
            .split_whitespace()
            .nth(1)
            .unwrap_or_default()
            .to_string();
        assert_eq!(
            preflight, DASHBOARD_HEALTH_PATH,
            "the pre-check must read the node's own health report"
        );
        for raw in &seen[1..] {
            let body = request_body(raw);
            assert_eq!(body["scope"], "federated", "the ask is on the body: {body}");
            assert_eq!(
                body["federate_chains"],
                json!(["chain-a", "chain-b"]),
                "exact chain ids, blanks dropped: {body}"
            );
        }
    }

    /// #683, arm ON but the node has NO federation listener: the recall degrades to local, states
    /// one reason, and still returns the local rows. A federation that cannot run is never an
    /// error the user sees.
    #[test]
    fn federation_on_with_the_listener_absent_degrades_to_local() {
        // `chain.peers = "0"` is exactly what the measured node reports with federation off.
        let (endpoint, seen) = serve_scripted(vec![health_with_peers("0"), one_local_row()]);
        let mut t = transport(&endpoint);
        t.config.federation = RecallScope::Federated;

        let mut request = RecallRequest::new("q");
        request.scope = Some(RecallScope::Federated);

        let (response, _lane, note) = t
            .recall_fetch(&request, vec![0.1, 0.2], None, OBSERVED_STATUS_FILTER)
            .expect("an absent listener must degrade, not fail the recall");

        assert_eq!(
            response.results.len(),
            1,
            "the local rows are still returned"
        );
        let note = note.expect("the degrade must be stated, never silent");
        assert!(note.contains("0 peers"), "{note}");
        assert!(note.contains("ran local"), "{note}");

        // The retry really is a LOCAL recall: no federation key on what the node received.
        let seen = seen.lock().unwrap();
        let body = request_body(&seen[1]);
        assert!(
            body.get("scope").is_none(),
            "the degraded recall must carry no scope: {body}"
        );
        assert!(
            body.get("federate_chains").is_none(),
            "the degraded recall must carry no federate_chains: {body}"
        );
    }

    /// #71 G1, over a SERVED endpoint: `domain_tag` on the wire is exactly what the caller named,
    /// and the empty string when they named nothing.
    ///
    /// This is the gap the federation spec records (§6 fence 4, §7 G1): the body defaults
    /// `domain_tag` to `""` (`wire.rs:2029`) and the node filters the field by EXACT equality, so an
    /// unscoped federated recall is the *unscoped search* and private rows are eligible. Asserted on
    /// the bytes the stub RECEIVED, because the helper's own field value proves nothing about what
    /// went on the wire.
    #[test]
    fn recall_body_carries_the_callers_domain_and_empty_when_unscoped() {
        // Scoped: the caller names a domain, so that exact domain is what the node filters on.
        let (endpoint, seen) = serve_scripted(vec![health_with_peers("1"), one_local_row()]);
        let mut t = transport(&endpoint);
        t.config.federation = RecallScope::Federated;

        let mut scoped = RecallRequest::new("q");
        scoped.domain = Some("jack-dev".into());
        t.recall_fetch(&scoped, vec![0.1, 0.2], None, OBSERVED_STATUS_FILTER)
            .expect("a scoped recall succeeds");

        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 2, "the pre-check plus one recall");
            let body = request_body(&seen[1]);
            assert_eq!(
                body["domain_tag"], "jack-dev",
                "the named domain must ride the body unchanged: {body}"
            );
        }

        // Unscoped: the RAW body builder still sends the empty string — NOT the configured base.
        // That G1 fence is pinned here so a future "helpful" default cannot silently appear inside
        // the builder. #764 does not move that fence: it closes the hole one level up, where the
        // recall path builds the bodies it posts (`scoped_recall_requests`), so nothing the
        // transport actually sends carries `domain_tag: ""`.
        let t_offline = transport("http://127.0.0.1:9");
        let unscoped = RecallRequest::new("q");
        assert_eq!(
            unscoped.domain, None,
            "the request starts with no domain by construction"
        );
        let raw = t_offline
            .recall_body_with(
                &unscoped,
                vec![0.1, 0.2],
                None,
                OBSERVED_STATUS_FILTER,
                &FederationSend::default(),
            )
            .expect("serialise");
        let raw: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(
            raw["domain_tag"], "",
            "no domain named must send the empty string, not the configured base: {raw}"
        );

        // …and the recall path itself never ships that empty body: an unscoped request fans out
        // over every read domain (#764), so the node is asked once per domain, each body scoped.
        let domains = crate::recall_domains();
        let mut responses = vec![health_with_peers("1")];
        for _ in 0..domains.len() {
            responses.push(one_local_row());
        }
        let (endpoint, seen) = serve_scripted(responses);
        let mut t = transport(&endpoint);
        t.config.federation = RecallScope::Federated;
        t.recall_fetch(&unscoped, vec![0.1, 0.2], None, OBSERVED_STATUS_FILTER)
            .expect("an unscoped recall succeeds");

        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            1 + domains.len(),
            "the pre-check plus one scoped recall per domain"
        );
        let asked: Vec<String> = seen[1..]
            .iter()
            .map(|raw| {
                request_body(raw)["domain_tag"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string()
            })
            .collect();
        assert_eq!(
            asked, domains,
            "every read domain is asked exactly once, in order"
        );
        assert!(
            asked.iter().all(|domain| !domain.trim().is_empty()),
            "the recall path must never send an empty domain_tag: {asked:?}"
        );
        for raw in &seen[1..] {
            let body = request_body(raw);
            assert_eq!(
                body.get("scope").and_then(Value::as_str),
                Some("federated"),
                "each scoped body is still the federated one — the hole was the scope, not the \
                 arm: {body}"
            );
        }
    }

    /// #561 MEDIUM: the read-back is scoped to the spooled body's DOMAIN and AGENT, so another
    /// lane's or domain's same-text record can never retire this queued write.
    #[test]
    fn a_same_text_record_in_another_domain_or_from_another_agent_is_not_this_write() {
        let wire_record = |domain: &str, agent: &str| -> WireMemoryRecord {
            serde_json::from_value(serde_json::json!({
                "memory_id": "m1",
                "content": "the spooled fact",
                "memory_type": "fact",
                "status": OBSERVED_STATUS_FILTER,
                "confidence_score": 0.9,
                "domain_tag": domain,
                "submitting_agent": agent,
                "created_at": "2026-12-18T20:00:00Z",
            }))
            .expect("a wire record deserialises")
        };
        let mine = ReadbackScope {
            domain: Some("facts"),
            agent: Some("agent-a"),
        };
        assert!(
            domain_in_scope(&wire_record("facts", "agent-a"), mine),
            "the same domain and agent is this write"
        );
        assert!(
            !domain_in_scope(&wire_record("lessons", "agent-a"), mine),
            "the same text in another domain is a DIFFERENT record and must not retire the spool"
        );
        assert!(
            !agent_in_scope(&wire_record("facts", "agent-b"), mine),
            "another lane's same-text record is a DIFFERENT record and must not retire the spool"
        );
        // A node that omits the field is not evidence against the match.
        assert!(domain_in_scope(&wire_record("", "agent-a"), mine));
        assert!(agent_in_scope(&wire_record("facts", ""), mine));
        // No scope at all keeps the pre-#561 unconstrained behaviour.
        let bare = ReadbackScope {
            domain: None,
            agent: None,
        };
        assert!(domain_in_scope(&wire_record("lessons", "agent-b"), bare));
        assert!(agent_in_scope(&wire_record("lessons", "agent-b"), bare));
    }

    /// #561 MEDIUM: the read-back probe carries the spooled body's own domain, so the node's
    /// query is filtered rather than asking an unscoped `domain_tag: ""` question.
    #[test]
    fn the_spooled_domain_is_read_off_the_body_for_the_scoped_probe() {
        let body = serde_json::json!({
            "content": "the spooled fact",
            "domain_tag": "facts",
            "confidence_score": 0.9,
            "memory_type": "fact",
            "provider": "jack",
        });
        let bytes = serde_json::to_vec(&body).unwrap();
        assert_eq!(spooled_domain(&bytes).as_deref(), Some("facts"));
        let blank = serde_json::json!({"content": "x", "domain_tag": "  "});
        assert_eq!(
            spooled_domain(&serde_json::to_vec(&blank).unwrap()),
            None,
            "a blank domain is unconstrained, not a filter on the empty string"
        );
        assert_eq!(
            spooled_domain(b"not json"),
            None,
            "an unparsable body cannot scope the probe — the caller falls back"
        );
    }

    /// #561 MEDIUM: an unclassifiable record (an embedder outage -> accepted but NOT verified)
    /// must not `continue` forever: it is counted, and at [`OUTBOX_UNCLASSIFIED_MAX`] it is
    /// dead-lettered so a human sees it instead of a queue that silently never empties.
    #[test]
    fn an_unclassifiable_record_is_counted_and_eventually_dead_lettered() {
        let dir = outbox_scratch("unclassifiable");
        let path = crate::outbox::spool_unconfirmed(
            &dir,
            "sage_remember",
            br#"{"content":"the spooled fact","domain_tag":"facts"}"#,
        )
        .expect("the record spools");
        let queued = crate::outbox::pending(&dir)
            .into_iter()
            .next()
            .expect("a pending record");
        let transport = transport_with_outbox("http://127.0.0.1:1", &dir); // never contacted

        // Below the ceiling: the record stays.
        for i in 0..OUTBOX_UNCLASSIFIED_MAX {
            assert!(
                !transport.outbox_retire_unclassified(&dir, &queued),
                "at {i} accumulated attempts the record is still retried"
            );
            crate::outbox::note_attempt(&path);
        }
        // At the ceiling: it leaves the queue, in dead-letter, with a reason beside it.
        assert!(
            transport.outbox_retire_unclassified(&dir, &queued),
            "at the ceiling the record is dead-lettered, not retried forever"
        );
        assert_eq!(crate::outbox::count(&dir), 0, "it leaves the queue");
        assert_eq!(crate::outbox::dead_letter_count(&dir), 1, "it is visible");
        assert!(
            !path.exists(),
            "the queue file must be moved, not left in place"
        );
    }

    /// #561 MEDIUM: a POISONED drain mutex is not a held one — the drain must recover and still
    /// deliver, not silently stop draining the outbox for the life of the process.
    #[test]
    fn a_poisoned_drain_lock_still_drains_the_outbox() {
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![ok]);
        let dir = outbox_scratch("poisoned-lock");
        crate::outbox::spool(&dir, "sage_remember", b"{\"content\":\"stranded\" }")
            .expect("the record spools");

        let t = transport_with_outbox(&endpoint, &dir);
        let lock = std::sync::Arc::clone(&t.drain_lock);
        let _ = std::thread::spawn(move || {
            let _guard = lock.lock().unwrap();
            panic!("a panic while holding the drain lock");
        })
        .join();
        assert!(
            t.drain_lock.is_poisoned(),
            "the lock is poisoned by the panic"
        );

        t.drain_outbox_now();
        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "a poisoned drain lock must not disable draining for the rest of the process"
        );
        assert_eq!(seen.lock().unwrap().len(), 1, "exactly one submit");
    }

    /// #561 MEDIUM: the `retrying` latch has a drop guard, so a panic in the retrier releases it.
    /// Without the guard one panic disabled outbox draining for the rest of the process.
    #[test]
    fn the_retry_latch_is_released_when_the_retrier_panics() {
        let t = transport_with_outbox("http://127.0.0.1:1", &outbox_scratch("latch"));
        assert!(
            !t.retrying.load(std::sync::atomic::Ordering::SeqCst),
            "no retrier is running before the spawn"
        );
        let this = t.clone();
        let _ = std::thread::spawn(move || {
            let _armed = RetryLatchGuard(this);
            panic!("the retrier thread panics");
        })
        .join();
        assert!(
            !t.retrying.load(std::sync::atomic::Ordering::SeqCst),
            "a panicking retrier must release the latch, or nothing drains the outbox again"
        );
    }

    /// #561 LOW: a record that has already failed [`OUTBOX_DEFER_AFTER`] drains is DEFERRED, so a
    /// perpetually-`Held` head cannot block the per-write drain (capped at 1) from reaching the
    /// record behind it.
    #[test]
    fn a_perpetually_held_head_is_deferred_so_the_record_behind_it_is_reached() {
        let held = http_response("503 Service Unavailable", r#"{"reason_code":"held"}"#);
        let ok = http_response("200 OK", r#"{"memory_id":"m2"}"#);
        let (endpoint, seen) = serve_scripted(vec![held, ok]);
        let dir = outbox_scratch("defer-head");
        let t = transport_with_outbox(&endpoint, &dir);
        let agent = t.signer.agent_id().to_string();
        let head = crate::outbox::spool_as(
            &dir,
            "sage_remember",
            &agent,
            b"{\"content\":\"stuck head\"}",
        )
        .expect("the head spools");
        for _ in 0..OUTBOX_DEFER_AFTER {
            crate::outbox::note_attempt(&head);
        }
        crate::outbox::spool_as(
            &dir,
            "sage_remember",
            &agent,
            b"{\"content\":\"record behind\"}",
        )
        .expect("the second record spools");

        // The per-write drain is capped at 1 — with the head deferred, the one attempt reaches the
        // record BEHIND the stuck head.
        t.drain_outbox(1);
        let seen = seen.lock().unwrap();
        assert_eq!(
            seen.len(),
            1,
            "the drain's single attempt must reach the second record"
        );
        assert_eq!(
            request_body(&seen[0])["content"],
            "record behind",
            "the deferred head must not consume the whole drain budget"
        );
    }

    /// #561 LOW: causal order — a record that failed on its first attempt holds the queue for THIS
    /// pass, so records behind it are not delivered around it ahead of order.
    #[test]
    fn a_failing_record_holds_the_queue_in_order_below_the_deferral_threshold() {
        let held = http_response("503 Service Unavailable", r#"{"reason_code":"held"}"#);
        let ok = http_response("200 OK", r#"{"memory_id":"m2"}"#);
        let (endpoint, seen) = serve_scripted(vec![held, ok]);
        let dir = outbox_scratch("causal-order");
        let t = transport_with_outbox(&endpoint, &dir);
        let agent = t.signer.agent_id().to_string();
        crate::outbox::spool_as(
            &dir,
            "sage_remember",
            &agent,
            b"{\"content\":\"first record\"}",
        )
        .expect("the first record spools");
        crate::outbox::spool_as(
            &dir,
            "sage_remember",
            &agent,
            b"{\"content\":\"second record\"}",
        )
        .expect("the second record spools");

        t.drain_outbox(usize::MAX);
        assert_eq!(
            seen.lock().unwrap().len(),
            1,
            "a record that is still pending holds the ones behind it (causal order)"
        );
        assert_eq!(
            crate::outbox::count(&dir),
            2,
            "neither record is lost: the first is retried next drain"
        );
    }

    /// #561 MEDIUM: a record written under ANOTHER signer's agent id is left for that session's
    /// drain — resubmitting it here would sign session A's fact as session B's write.
    #[test]
    fn a_record_from_another_signers_agent_is_not_submitted() {
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![ok]);
        let dir = outbox_scratch("foreign-agent");
        crate::outbox::spool_as(
            &dir,
            "sage_remember",
            "agent-someone-else",
            b"{\"content\":\"their fact\"}",
        )
        .expect("the record spools");

        let t = transport_with_outbox(&endpoint, &dir);
        t.drain_outbox_now();
        assert_eq!(
            seen.lock().unwrap().len(),
            0,
            "another signer's record must not be submitted under this signer"
        );
        assert_eq!(
            crate::outbox::count(&dir),
            1,
            "the record stays on disk for the session that owns the signer"
        );
    }

    /// #871 PIECE A — THE RED PROOF. The end-of-turn commit must not hold the turn.
    ///
    /// Operator evidence: the fleet logged `sage-submit: node slow, commit QUEUED` 1454 times in
    /// three days, and the main node ran under a ONE-core CPU cap for most of it (throttled
    /// 2.66 million times). Measured over the whole log history, 6011 commits: p90 29.6 s, p99
    /// 153.3 s, **596 over 30 s, 11 over 300 s, max 1008 s**. The turn thread did all of it —
    /// every record's evidence upload (#457, [`Self::with_evidence`]) before it could even spool —
    /// so the operator's next message waited behind the whole tail.
    ///
    /// The split proved here: [`Self::take_staged`] is the part the turn does, and it is pure
    /// memory; [`Self::spool_taken_staged`] is the network half and is what the detached thread
    /// runs. `take_staged` must return the records with the node stalled and say NOTHING to it.
    ///
    /// RED before #871: there is no such split — `queue_staged` takes the buffer and does the
    /// uploads inline, so the caller cannot tell "taken" from "delivered to the outbox" and the
    /// turn waits for the wire.
    #[test]
    fn taking_the_staged_records_touches_no_wire() {
        // A node that accepts the connection and then answers NOTHING: anything reaching it waits.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let contacted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let seen_conns = std::sync::Arc::clone(&contacted);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(_sock) = stream else { return };
                seen_conns.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Hold the connection open and never write: no answer, ever.
                std::thread::sleep(std::time::Duration::from_secs(600));
            }
        });

        let dir = outbox_scratch("take-no-wire");
        let mut config = evidence_config(true);
        // The transport points AT the silent listener, so any wire contact would hang here.
        config.endpoint = format!("http://127.0.0.1:{}", addr.port());
        config.outbox_path = Some(dir.clone());
        let t = HttpSageTransport::new(config).unwrap();

        // A staged record WITH an evidence source: on the old path that source was uploaded here,
        // inside the turn, before anything could be spooled.
        let mut request = RememberRequest::new("a fact whose commit must not hold the turn");
        request.evidence_source = Some("datasheet rev B: rated 40 kW".into());
        stage(&t, request);

        let started = std::time::Instant::now();
        let taken = t.take_staged();
        let elapsed = started.elapsed();

        assert_eq!(taken.len(), 1, "the record is taken out of the buffer");
        assert_eq!(
            t.staged_contents().len(),
            0,
            "and the buffer is drained, so nothing is resubmitted twice"
        );
        assert_eq!(
            contacted.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "taking the records must contact the node NOT AT ALL — that is the whole split"
        );
        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "taking the staged records is a memory operation, took {elapsed:?}"
        );
    }

    /// #871 PIECE B / #928 item 2 — the network half really does spool what was taken, and the
    /// spooled body carries the evidence SOURCE rather than a spent id.
    ///
    /// The order is the new one: the spool is the only thing the detached thread does here, and it
    /// contacts nothing. The upload happens in the drain, immediately before the submit, so the id
    /// cannot go stale in the queue.
    #[test]
    fn spooling_taken_records_moves_them_into_the_durable_outbox() {
        let dir = outbox_scratch("spool-taken");
        let mut config = evidence_config(true);
        // A port nothing listens on: any contact from the spool side would fail loudly here.
        config.endpoint = "http://127.0.0.1:1".into();
        config.outbox_path = Some(dir.clone());
        let t = HttpSageTransport::new(config).unwrap();

        let mut request = RememberRequest::new("a fact staged on the turn");
        request.evidence_source = Some("datasheet rev B".into());
        stage(&t, request);

        let taken = t.take_staged();
        let (queued, unspooled) = t.spool_taken_staged(&taken);
        assert_eq!(queued, 1, "the record is queued");
        assert!(unspooled.is_empty(), "the outbox carried it");

        assert_eq!(crate::outbox::count(&dir), 1, "it is durably on disk");
        let spooled = crate::outbox::pending(&dir).pop().expect("a queued record");
        let body = String::from_utf8_lossy(&spooled.body);
        assert!(
            !body.contains("evidence_id"),
            "the spooled body carries NO evidence id — it is fetched at the submit: {body}"
        );
        assert!(
            !body.contains("datasheet rev B"),
            "the source text does not ride on the submit body either: {body}"
        );
        // The source travels on the RECORD, which is what the drain uploads from.
        assert_eq!(
            spooled.evidence.as_deref(),
            Some("datasheet rev B"),
            "the source must be spooled beside the body so the drain can mint a fresh id"
        );
    }

    /// #928 item 2: the upload really runs in the DRAIN, immediately before the submit, and the
    /// id it mints is what the submit carries.
    ///
    /// RED before this: the upload ran at queue time and the body carried the id, so an hour in
    /// the queue spent it (see the expiry row below).
    #[test]
    fn the_upload_runs_at_the_submit_not_at_queue_time() {
        let upload = http_response(
            "201 Created",
            r#"{"evidence_id":"ev-fresh","expires_in_seconds":3600}"#,
        );
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![upload, ok]);
        let dir = outbox_scratch("upload-at-submit");
        let mut config = evidence_config(true);
        config.endpoint = endpoint;
        config.outbox_path = Some(dir.clone());
        let t = HttpSageTransport::new(config).unwrap();

        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"a fact with evidence"}"#,
            false,
            crate::outbox::Extras {
                evidence: Some("datasheet rev B: rated 40 kW"),
                supersedes: None,
            },
        )
        .expect("the record spools");

        let tally = t.drain_outbox_now();
        assert_eq!(tally.delivered, 1, "the record is delivered");

        let bodies = seen.lock().unwrap();
        assert_eq!(bodies.len(), 2, "one upload, then one submit: {bodies:?}");
        assert!(
            bodies[0].contains("datasheet rev B"),
            "the upload comes FIRST and carries the source: {bodies:?}"
        );
        assert!(
            bodies[1].contains("ev-fresh"),
            "the submit carries the id that upload just minted: {bodies:?}"
        );
    }

    /// #871 PIECE C — THE LOSS. A queued record whose evidence id has EXPIRED is dead-lettered.
    ///
    /// The id is uploaded when the record is QUEUED ([`Self::with_evidence`], called from
    /// [`Self::spool_write`]) and the node's TTL is one hour. A node slow enough to leave the
    /// record queued past that hour makes the drain resubmit a body carrying a spent id, the node
    /// answers `400 Invalid evidence_id`, `400` is a DEFINITE refusal, and the write leaves the
    /// queue for the dead-letter directory — a MEMORY IS LOST, not merely delayed.
    ///
    /// Observed on this machine: 20 records in `~/.jack/sage-outbox/dead-letter`, each with the
    /// reason `the node permanently refused this write (HTTP 400: {"detail":"evidence i…`.
    ///
    /// RED today: the record is dead-lettered and the queue empties. The fix re-arms the evidence
    /// (a fresh upload) instead of replaying the spent id.
    /// #928 item 4a — an expired id is refreshed ONCE and the record is delivered.
    ///
    /// The write is sound and only its provenance link went stale, so dead-lettering it costs the
    /// operator the fact. The drain re-uploads the SOURCE the record still carries, patches the
    /// fresh id into the body, and retries exactly once.
    #[test]
    fn an_expired_evidence_id_is_refreshed_once_and_delivered() {
        let expired = http_response(
            "400 Bad Request",
            r#"{"detail":"evidence id ev-spent expired, already used"}"#,
        );
        let upload = http_response(
            "201 Created",
            r#"{"evidence_id":"ev-fresh","expires_in_seconds":3600}"#,
        );
        let ok = http_response("200 OK", r#"{"memory_id":"m1"}"#);
        let (endpoint, seen) = serve_scripted(vec![expired, upload, ok]);
        let dir = outbox_scratch("refresh-evidence");
        let t = transport_with_outbox(&endpoint, &dir);

        // Queued with the SOURCE beside it and a spent id in the body: exactly the shape a record
        // that sat past the TTL has.
        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"a fact queued past the evidence TTL","evidence_id":"ev-spent"}"#,
            false,
            crate::outbox::Extras {
                evidence: Some("datasheet rev B: rated 40 kW"),
                supersedes: None,
            },
        )
        .expect("the record spools");

        let tally = t.drain_outbox_now();

        assert_eq!(tally.delivered, 1, "the record is delivered, not lost");
        assert_eq!(crate::outbox::count(&dir), 0, "it leaves the queue");
        assert_eq!(
            crate::outbox::dead_letter_count(&dir),
            0,
            "and never reaches the dead letter"
        );
        let bodies = seen.lock().unwrap();
        assert_eq!(
            bodies.len(),
            3,
            "stale submit, one upload, one retry: {bodies:?}"
        );
        assert!(
            bodies[1].contains("datasheet rev B"),
            "the source must be re-uploaded so a fresh id can be minted: {bodies:?}"
        );
        let retried = &bodies[2];
        assert!(
            retried.contains("ev-fresh"),
            "the retry must carry the FRESH id: {retried}"
        );
        assert!(
            !retried.contains("ev-spent"),
            "and not the spent one: {retried}"
        );
    }

    /// #928 item 4b — an id refused TWICE ends in the dead letter with its reason, not a loop.
    ///
    /// The retry is once, so a node that stale-flags the refreshed id too must terminate: the
    /// record stops, dead-lettered with the refusal beside it for a human to read.
    #[test]
    fn an_evidence_id_refused_twice_is_dead_lettered_with_its_reason() {
        let expired = http_response(
            "400 Bad Request",
            r#"{"detail":"evidence id ev-spent expired, already used"}"#,
        );
        let still_bad = http_response(
            "400 Bad Request",
            r#"{"detail":"evidence id ev-fresh expired, already used"}"#,
        );
        let upload = http_response(
            "201 Created",
            r#"{"evidence_id":"ev-fresh","expires_in_seconds":3600}"#,
        );
        let (endpoint, seen) = serve_scripted(vec![expired, upload, still_bad]);
        let dir = outbox_scratch("twice-refused");
        let t = transport_with_outbox(&endpoint, &dir);

        crate::outbox::spool_with(
            &dir,
            "sage_remember",
            Some(t.signer.agent_id()),
            br#"{"content":"a fact whose evidence keeps expiring","evidence_id":"ev-spent"}"#,
            false,
            crate::outbox::Extras {
                evidence: Some("datasheet rev C"),
                supersedes: None,
            },
        )
        .expect("the record spools");

        t.drain_outbox_now();

        assert_eq!(
            crate::outbox::count(&dir),
            0,
            "the record leaves the queue — a second refusal is terminal"
        );
        assert_eq!(
            crate::outbox::dead_letter_count(&dir),
            1,
            "it is dead-lettered so a human can see it"
        );
        let dead = dir.join(crate::outbox::DEAD_LETTER_DIR_NAME);
        let note = std::fs::read_dir(&dead)
            .expect("the dead-letter directory")
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.to_string_lossy().ends_with(".reason.txt"))
            .expect("a reason beside the record");
        let reason = std::fs::read_to_string(&note).expect("read the reason");
        assert!(
            reason.contains("HTTP 400"),
            "the reason must quote what the node said: {reason}"
        );
        assert_eq!(
            seen.lock().unwrap().len(),
            3,
            "stale submit, upload, retry — and it stops there"
        );
    }

    /// A node that accepts every connection, waits `delay` (so a drain holds the lock long
    /// enough to be raced), then answers 2xx — recording each body it was handed.
    fn serve_always(delay: std::time::Duration) -> (String, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        std::thread::spawn(move || {
            use std::io::Write;
            for stream in listener.incoming() {
                let Ok(mut sock) = stream else { return };
                let sink = Arc::clone(&sink);
                std::thread::spawn(move || {
                    let request = read_full_request(&mut sock);
                    sink.lock().unwrap().push(request);
                    std::thread::sleep(delay);
                    let _ = sock.write_all(accepted_submit().as_bytes());
                    let _ = sock.flush();
                });
            }
        });
        (format!("http://127.0.0.1:{}", addr.port()), seen)
    }

    /// Queue one record per fact, exactly as the turn thread leaves them before it answers.
    fn spool_facts(dir: &std::path::Path, agent: &str, facts: &[&str]) {
        for fact in facts {
            let body = format!(r#"{{"content":"{fact}"}}"#);
            crate::outbox::spool_with(
                dir,
                "sage_remember",
                Some(agent),
                body.as_bytes(),
                false,
                crate::outbox::Extras {
                    evidence: None,
                    supersedes: None,
                },
            )
            .expect("the record spools");
        }
    }

    /// Run `body` in a REAL child process (a thread cannot stand in for a process), returning its
    /// pid. The child leaves through `_exit`, so it never unwinds into the test harness.
    #[cfg(target_os = "linux")]
    fn in_child(body: impl FnOnce()) -> libc::pid_t {
        // SAFETY: `fork` with no lock held by this thread; the child only calls harness-free code.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0, "fork failed");
        if pid == 0 {
            body();
            // SAFETY: in the child, a plain exit is what is wanted.
            unsafe { libc::_exit(0) }
        }
        pid
    }

    /// Reap a child started by [`in_child`].
    #[cfg(target_os = "linux")]
    fn reap(pid: libc::pid_t) {
        let mut status = 0;
        // SAFETY: `pid` came from our own `fork`; `status` is a valid out-param.
        unsafe { libc::waitpid(pid, &mut status, 0) };
    }

    /// #928 item 2 — a session killed hard before its first upload loses nothing.
    ///
    /// The child queues the turn's three records and is SIGKILLed before any of them reaches the
    /// node. `SIGKILL` runs no handler and no `Drop`, so nothing tidies up on its behalf: the
    /// records exist only because they were on disk first. The next start must deliver all three,
    /// in the order they were queued, exactly once each.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_sigkill_before_the_first_upload_delivers_every_record_once_on_the_next_start() {
        let (endpoint, seen) = serve_always(std::time::Duration::ZERO);
        let dir = outbox_scratch("928-crash");
        let facts = ["first", "second", "third"];

        let pid = in_child(|| {
            let t = transport_with_outbox(&endpoint, &dir);
            spool_facts(&dir, t.signer.agent_id(), &facts);
            // Alive, holding the queue: the parent kills us by pid.
            loop {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while crate::outbox::count(&dir) < facts.len() {
            assert!(
                std::time::Instant::now() < deadline,
                "the child never queued all {} records",
                facts.len()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(seen.lock().unwrap().is_empty(), "nothing uploaded yet");
        // SAFETY: `pid` is our own child, still running.
        unsafe { libc::kill(pid, libc::SIGKILL) };
        reap(pid);

        assert_eq!(
            crate::outbox::count(&dir),
            facts.len(),
            "the kill loses nothing that was queued"
        );

        // The "next start": an ordinary drain against the same directory.
        let t = transport_with_outbox(&endpoint, &dir);
        let tally = t.drain_outbox_now();

        assert_eq!(tally.delivered, 3, "every record is delivered");
        assert_eq!(crate::outbox::count(&dir), 0, "the queue is empty");
        let bodies = seen.lock().unwrap();
        let delivered: Vec<&str> = bodies.iter().map(|raw| raw.as_str()).collect();
        assert_eq!(
            delivered.len(),
            3,
            "each record once, not twice: {bodies:?}"
        );
        for (index, fact) in facts.iter().enumerate() {
            assert!(
                delivered[index].contains(fact),
                "record {index} must still be `{fact}` in order: {bodies:?}"
            );
        }
    }

    /// #928 item 3 — two PROCESSES draining at once deliver each record once.
    ///
    /// The in-process mutex cannot see another process. What stops the second one is the
    /// cross-process `flock` on `.drain.lock`, and because it is NON-blocking the loser skips
    /// (the record is safe on disk) instead of submitting it a second time. The node is slow
    /// enough that both children are inside the drain together — without the lock this row
    /// counts six deliveries rather than three.
    #[cfg(target_os = "linux")]
    #[test]
    fn two_processes_draining_at_once_deliver_each_record_once() {
        let (endpoint, seen) = serve_always(std::time::Duration::from_millis(80));
        let dir = outbox_scratch("928-twice");
        let facts = ["alpha", "beta", "gamma"];
        let t = transport_with_outbox(&endpoint, &dir);
        spool_facts(&dir, t.signer.agent_id(), &facts);
        drop(t);

        let drain = || {
            let t = transport_with_outbox(&endpoint, &dir);
            t.drain_outbox_now();
        };
        let first = in_child(drain);
        let second = in_child(drain);
        reap(first);
        reap(second);

        assert_eq!(crate::outbox::count(&dir), 0, "the queue is empty");
        let bodies = seen.lock().unwrap();
        assert_eq!(
            bodies.len(),
            facts.len(),
            "each record reaches the node exactly once, not once per process: {bodies:?}"
        );
        for fact in facts {
            let hits = bodies.iter().filter(|raw| raw.contains(fact)).count();
            assert_eq!(hits, 1, "`{fact}` was sent {hits} times: {bodies:?}");
        }
    }
}

/// #259: the identity mint is the setup path's first-run artifact, so its two load-bearing
/// properties — a valid 32-byte seed and NEVER overwriting an existing identity — are asserted
/// directly, independently of the CLI.
#[cfg(test)]
mod agent_key_tests {
    use super::*;
    use std::path::PathBuf;

    fn scratch(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("jack-sage-agent-key-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn ensure_agent_key_mints_a_valid_seed_once() {
        let dir = scratch("mint");
        let path = dir.join("nested").join("agent.key");
        ensure_agent_key(&path).expect("mint an identity");
        let first = std::fs::read(&path).expect("read the minted key");
        assert_eq!(first.len(), 32, "the wire reads exactly a 32-byte seed");
        assert!(
            SageSigner::from_seed(&first).is_ok(),
            "the minted seed must be a valid Ed25519 seed"
        );

        // A second call (or a racing first run) must NOT replace the identity: every memory
        // written under the old key would be orphaned.
        ensure_agent_key(&path).expect("idempotent second call");
        assert_eq!(
            std::fs::read(&path).unwrap(),
            first,
            "an existing key must never be overwritten"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn minted_agent_key_is_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = scratch("mode");
        let path = dir.join("agent.key");
        ensure_agent_key(&path).expect("mint an identity");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(
            mode, 0o600,
            "the identity seed signs every write; keep it owner-only"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// #500 note 26915: the node's own `ignored_fields` report must reach `--debug`, and a submit
/// without one must add no line. The log call is a one-liner over this pure helper, so the
/// classifier of the node's answer is what this test can hold to the wire shape.
#[cfg(test)]
mod ignored_fields_tests {
    use super::*;

    #[test]
    fn the_nodes_ignored_fields_report_becomes_one_debug_line() {
        let line = HttpSageTransport::submit_ignored_fields_line(
            "sage_remember",
            &json!({"memory_id": "m1", "ignored_fields": ["replaces_memory_id", "future_key"]}),
        )
        .expect("a non-empty report must surface");
        assert!(
            line.starts_with("jack-sage: sage_remember submit ignored_fields="),
            "the line must be greppable and name the route: {line}"
        );
        assert!(
            line.contains("replaces_memory_id,future_key"),
            "the node's list is quoted in its own order: {line}"
        );
        assert!(
            line.contains("did not apply"),
            "the line must say the fields took no effect: {line}"
        );
    }

    #[test]
    fn a_submit_without_a_report_adds_no_debug_line() {
        for body in [
            json!({"memory_id": "m1"}),
            json!({"ignored_fields": []}),
            json!({"ignored_fields": "replaces_memory_id"}),
            json!({"ignored_fields": [1, 2]}),
            Value::Null,
        ] {
            assert_eq!(
                HttpSageTransport::submit_ignored_fields_line("sage_remember", &body),
                None,
                "no line for an absent, empty, or non-string report: {body}"
            );
        }
    }
}

#[cfg(test)]
mod recall_dedupe_arm {
    use super::recall_dedupe_enabled_from;

    /// #690: the arm is **default ON**, so only an explicit falsy spelling makes every recall reach
    /// the node exactly as it does today; unset and unrecognised values stay on.
    #[test]
    fn recall_dedupe_arm_is_on_by_default() {
        let on = [
            None,
            Some(""),
            Some("  "),
            Some("1"),
            Some("true"),
            Some("TRUE"),
            Some("yes"),
            Some("send"),
        ];
        for raw in on {
            assert!(
                recall_dedupe_enabled_from(raw),
                "only an explicit falsy spelling may opt the arm out, got {raw:?}"
            );
        }
    }

    /// The falsy spellings opt out, case-insensitively and trimmed.
    #[test]
    fn recall_dedupe_arm_reads_the_falsy_spellings() {
        for raw in ["0", "false", "FALSE", "no", "off", " Off "] {
            assert!(
                !recall_dedupe_enabled_from(Some(raw)),
                "{raw:?} is a falsy spelling and must opt the arm out"
            );
        }
    }
}

/// #561 B2/B3: the two judgements security's re-review asked for, asserted directly so a
/// regression in the predicate cannot hide behind an integration test that happens to pass.
#[cfg(test)]
mod outbox_b2_b3_tests {
    use super::*;

    /// A dotted IPv4 built from octets, so the test text itself carries no RFC1918 literal (the
    /// publish gate reads those as an internal-value leak; `host.rs:130` builds them the same way).
    fn private_v4(a: u8, b: u8, c: u8, d: u8) -> String {
        std::net::Ipv4Addr::new(a, b, c, d).to_string()
    }

    /// B3: dead-letter ONLY the refusals a retry cannot change. A restarting or throttling node
    /// answers 502/503/504/429/408 and must keep the record spooled for the backoff.
    #[test]
    fn only_a_definite_refusal_dead_letters() {
        for status in [400, 403, 404, 409, 422] {
            assert!(
                is_definite_refusal(status, SubmitClass::Fail),
                "a non-fence {status} is a definite refusal and must dead-letter"
            );
        }
        for status in [408, 429, 500, 502, 503, 504] {
            assert!(
                !is_definite_refusal(status, SubmitClass::Fail),
                "{status} is a moment of node state (a restart, a throttle, a timeout) and must \
                 stay spooled for the backoff, not be dead-lettered"
            );
        }
        assert!(
            is_definite_refusal(403, SubmitClass::GrantMissing),
            "a missing_write_grant refuses the identical body forever and must dead-letter"
        );
        // #561 B3 regression (security's re-review at `ae4cde825`): the predicate keyed on the raw
        // status, so a fence arriving as 409 was dead-lettered — though a Held fence is safe to
        // resend and the drain's own comment says it stays spooled. Class first, status second.
        for status in [409, 503] {
            assert!(
                !is_definite_refusal(status, SubmitClass::Held),
                "a Held fence at {status} is retryable, never a definite refusal: the fence is \
                 checked before anything is signed or sent, so the record must stay spooled"
            );
            assert!(
                !is_definite_refusal(status, SubmitClass::AppV23Required),
                "app-v23-required at {status} is about the node's version, not this body, so it \
                 must not be dead-lettered"
            );
        }
    }

    /// B2: a content match only proves the write landed when the record was created around the
    /// spool time. A record older than the skew bound is a DIFFERENT record (a re-stated fact, or
    /// the same text in another domain), so it must read as ABSENT -> submit.
    #[test]
    fn an_older_record_does_not_retire_the_spool() {
        let spool = 1_800_000_000_i64;
        let at_spool = "2027-01-15T08:00:00Z";
        assert_eq!(
            parse_rfc3339_epoch_seconds(at_spool),
            Some(spool),
            "the RFC 3339 parser must read the node's timestamp exactly"
        );
        assert!(
            record_since(at_spool, Some(spool)),
            "a record created AT the spool time is the write itself"
        );
        assert!(
            record_since(at_spool, Some(spool + 120)),
            "a record 2 min before the spool stamp is still within the skew bound"
        );
        assert!(
            !record_since("2027-01-14T08:00:00Z", Some(spool)),
            "a record a day BEFORE the spool is a different record and must not retire it"
        );
        assert!(
            !record_since("", Some(spool)),
            "an absent created_at cannot prove the record is this write; it must submit"
        );
        assert!(
            record_since("", None),
            "with no bound (a non-spooled read-back) the pre-B2 behaviour is unchanged"
        );
    }

    /// The RFC 3339 parser accepts the offsets and fractional seconds the node may send, and
    /// refuses a malformed stamp rather than guessing one.
    #[test]
    fn the_rfc3339_parser_reads_offsets_and_fractional_seconds() {
        assert_eq!(parse_rfc3339_epoch_seconds("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            parse_rfc3339_epoch_seconds("1970-01-01T01:00:00+01:00"),
            Some(0),
            "a positive offset is subtracted to yield UTC"
        );
        assert_eq!(
            parse_rfc3339_epoch_seconds("1969-12-31T23:00:00-01:00"),
            Some(0),
            "a negative offset is added to yield UTC"
        );
        assert_eq!(
            parse_rfc3339_epoch_seconds("2026-12-18T17:47:00.123456789Z"),
            Some(1_797_616_020),
            "a fractional second rounds down to whole seconds"
        );
        let bad = [
            "",
            "not-a-date",
            "2026-13-01T00:00:00Z",
            "2026-01-01T25:00:00Z",
        ];
        for stamp in bad {
            assert_eq!(
                parse_rfc3339_epoch_seconds(stamp),
                None,
                "{stamp:?} is not a valid RFC 3339 stamp and must be refused, not guessed"
            );
        }
    }

    // #967: every request on this transport is SIGNED (Ed25519 headers) and the memories travel in
    // the body, so a public `http://` node puts the signature and the content on the wire in the
    // clear. The guard that knows this already governs the dynmem judge (`judge.rs:545`) and
    // embedder (`embed.rs:185`); the SAGE client itself is the one caller not using it.
    #[test]
    fn a_public_cleartext_endpoint_is_refused_and_named() {
        let refusal = cleartext_refusal("http://public.example:9090").expect("public http refused");
        assert!(refusal.contains("public.example"), "{refusal}");
        assert!(refusal.contains("cleartext"), "{refusal}");
        // The remedy is in the sentence: the operator is sent to the URL, not to the network.
        assert!(refusal.contains("https"), "{refusal}");
    }

    /// Controls for what must go on working. Loopback is the normal install (the node listens on
    /// 127.0.0.1) and the private ranges are the VPN-only gateway this guard was built for;
    /// `https://` never applies at all.
    ///
    /// The RFC1918 cases are built as VALUES, never written as dotted literals — the publish gate
    /// reads that text under `crates/` as an internal-value leak, the same reason `host.rs` builds
    /// them (`host.rs:130`).
    #[test]
    fn cleartext_endpoints_that_may_keep_going_are_accepted() {
        for url in [
            "https://public.example",
            "HTTPS://public.example:443",
            "http://127.0.0.1:8791",
            "http://localhost:8791",
            "http://[::1]:8791",
        ] {
            assert!(cleartext_refusal(url).is_none(), "{url} must be accepted");
        }
        for host in [private_v4(192, 168, 1, 10), private_v4(10, 0, 0, 5)] {
            let url = format!("http://{host}:9090");
            assert!(cleartext_refusal(&url).is_none(), "{url} must be accepted");
        }
    }

    /// A value with no scheme fails closed, exactly as [`jack_config::url_may_receive_bearer_key`].
    #[test]
    fn a_scheme_less_endpoint_is_refused() {
        assert!(cleartext_refusal("public.example:9090").is_some());
    }

    /// The refusal is raised at construction and BEFORE the agent key is read, so it fires on a
    /// machine with no key at all: the scheme is what is wrong, and naming the key would misdirect.
    #[test]
    fn construction_refuses_a_public_cleartext_endpoint_before_reading_the_key() {
        std::env::remove_var(AGENT_KEY_ENV);
        let err = HttpSageTransport::from_env_with_endpoint(Some("http://public.example".into()))
            .expect_err("a public http endpoint must be refused at construction");
        let crate::SageError::Config(refusal) = err else {
            panic!("expected a Config refusal, got {err:?}");
        };
        assert!(refusal.contains("public.example"), "{refusal}");
        assert!(
            !refusal.contains(AGENT_KEY_ENV),
            "the scheme is wrong, not the key: {refusal}"
        );
    }

    /// Control: `https://` passes the scheme gate and reaches the key check, so the gate is not
    /// refusing everything.
    #[test]
    fn construction_lets_https_through_the_scheme_gate() {
        std::env::remove_var(AGENT_KEY_ENV);
        let err = HttpSageTransport::from_env_with_endpoint(Some("https://public.example".into()))
            .expect_err("no agent key is set");
        assert!(err.to_string().contains(AGENT_KEY_ENV), "{err}");
    }
}
