//! # jack-sage — the SAGE **client** seam (issue #93)
//!
//! This crate reproduces the **client** half of the SAGE contract pinned by
//! `docs/spec/sage/sage-client.md` (#91), grounded in the M0 capture
//! `docs/spec/sage/sage-bridges.md` (#11):
//!
//! - **Recall** — [`RecallRequest`] / [`RecallEnvelope`] / [`MemoryRecord`], with the node's
//!   confidence floor and the count it withheld (§2), plus an explicit
//!   [empty-vs-broken discriminator](RecallOutcome).
//! - **Record** — [`RememberRequest`] and the *staged* result [`StagedRecord`] (§3). Recording
//!   is turn-scoped and verification-gated.
//! - **Fitness** — [`ReflectRequest`], the per-task two-sided reflection (§4).
//! - **Curator** — [`BacklogRequest`] / [`TaskRequest`] over the SAGE kanban (§5);
//!   `sage_backlog` returns only the calling agent's tasks.
//! - **Hook wiring** — [`HookedSage`] drives the client from the `jack-hooks` lifecycle
//!   ([`HookedSage::dispatch`]): `SessionStart` prefetches committed memories (a session starts
//!   warm), the per-turn path recalls mid-turn, and `Stop` submits the reflection + reconciles
//!   the board (§6).
//!
//! ## What is deliberately NOT here
//!
//! - **The wire to the SAGE node** is now implemented: [`HttpSageTransport`] reproduces the
//!   captured recall RPC (two signed round-trips — `POST /v1/embed` then the recall call, with
//!   the client-side rename onto the §2.2 envelope). The recall call is `POST /v1/memory/hybrid`
//!   by default (#436 S1b): that is the only lane on which the node's cross-encoder reranker
//!   orders the results; a node without it falls open to `POST /v1/memory/query` (or the text
//!   lane on a non-semantic embed space), and the envelope's `recall_mode` names the lane that
//!   actually ran. See the crate module [`wire`](crate) docs and fixture `sage-recall-wire.json`.
//!   Any tool not on that wire still reports the node as unreachable.
//! - **The committed `sage_remember` response.** Only the *staging* shape is observed (§3); a
//!   real commit mutates shared memory. [`StagedRecord`] is the authoritative client-side
//!   result; the commit *response* is still held (the write request shape is observed).
//! - **The fitness aggregate / ratchet**, the **curator sub-agent's decision logic**, and
//!   **federation** — banner-described or schema-only, not observed (§4–§7).
//!
//! ## Empty vs broken (the gate-vacuity guard)
//!
//! A recall that returns **nothing** is ambiguous, and the M5 gate once scored parity against a
//! zero-byte capture. So recall never collapses "nothing" into one value:
//!
//! | Caller sees | Meaning |
//! |---|---|
//! | `Err(SageError::…)` | **BROKEN / unreachable** — the node could not be asked |
//! | `Ok(RecallOutcome::Empty)` | node answered; **no data exists** for the query |
//! | `Ok(RecallOutcome::Withheld)` | node answered; **data exists** but sits below the floor |
//! | `Ok(RecallOutcome::Records)` | node answered; **data returned** |
//!
//! Whenever data **exists** (records returned, or matches withheld by the floor), the rendered
//! context carries [`MEMORY_SENTINEL`]; an empty store carries no sentinel and is a distinct
//! `Ok`, never an error. See [`RecallOutcome::sentinel`] and [`RecallOutcome::has_data`].

#![deny(missing_docs)]

// Embed-tier selection for the local embedding server (#227 / #357 S4): GPU → CPU → remote,
// probed with a fixed 1536-dim request, every rejection named. Selection logic only; wiring it
// into the live recall path is a follow-up so this slice cannot churn the recall envelope.
pub mod embed_tier;

// The CUDA JIT cache shared by every `llama-server` Jack launches (#506): one persistent
// directory under the config home plus a 4 GiB cap, so a warm kernel set loads inside Ollama's
// 30 s discovery watchdog after a true first cold JIT (~145 s in the supervisor's probe).
pub mod cuda_cache;

// The **process** half of the same tier (#227): locate the installed llama-server + GGUF,
// spawn it on loopback with the operator's measured flags, fall back GPU → CPU by probe, and
// kill+wait it so it cannot outlive Jack. [`embed_server::start_tiered`] is the node-start
// entry point jack-cli calls; the configured remote is its third candidate, never an override.
pub mod embed_server;

// The reranker tier (#436 S1 / #505): SAGE's managed llama.cpp sidecar on loopback 8082 is the CPU
// fallback, and Jack asks the node's own setup routes to install/download/start it. When the
// placement grants the reranker a device and the install record names a launchable engine, Jack
// starts the same binary itself on a dynamic loopback port with `-ngl`, points the node at it as a
// manual/unmanaged endpoint (signed settings save), and reaps it on teardown. Both paths are probed
// with a real rerank call; a failed rerank silently keeps RRF ordering, so the measured latency is
// reported beside the `SAGE_RERANK_TIMEOUT_MS` budget.
pub mod rerank_server;

// The **operator review surface** for memories the SAGE memory gate holds (#436 S2): the node's
// own dashboard routes, read and decided the way its local dashboard does. Separate from the
// signed agent transport on purpose — a signed agent is not an operator on these routes.
pub mod review;

// The memory gate (#436 S3), route (a): SAGE's OWN local judge through its managed Ollama. Jack
// supplies `SAGE_LOCAL_JUDGE_MODEL`, asks the node to install/start Ollama at first run, and
// VERIFIES the gate from the node's own `/v1/dashboard/health` report. It never serves or spawns
// the judge. The gate itself stays OFF by default.
pub mod judge_server;

// GPU-first placement for every local model (#505): enumerate GPU devices and their free VRAM,
// give the embedder / reranker / judge an approximate need, and place each on the GPU when it
// fits, falling back to the CPU per model. Pure and injectable, so the fit-or-fallback rule (and
// the operator's override) is a unit test rather than a function of the host's graphics card.
pub mod placement;

mod client;
mod hooks;
mod http;
// The OPT-IN remote managed SAGE node (#691, second blocker): a node that is not on this machine is
// admitted only when the operator has pinned its TLS identity, and the pin is enforced on the data
// channel itself. The default stays local-only -- `owns_url` still requires a live local sentinel.
pub mod remote;
mod request;
mod response;
// The throwaway TLS identity the pin tests handshake against used to live here, behind a
// `remote-testkit` feature. It is `crates/jack-sage-testkit` now: a release build runs
// `--all-features`, which turned that feature ON in every shipped artifact, so no feature of
// THIS crate can safely hold a test key. Reach it as a dev-dependency instead.
// The SAGE memory-WRITE result classifier (#210, H-57), wired into the transport: every
// `/v1/memory/submit` answer is classified before it is acted on, so an indeterminate write is
// never resubmitted and a generic 503 is never blind-retried. The failure is no longer discarded
// (the `sage_remember` caller reports it), and `JACK_SAGE_VERIFY_WRITE` opts into a read-back.
mod submit_class;
mod wire;

// Recall outcome feedback (#695): report helped/hurt/unused for a memory that was recalled into a
// choice, so the node's outcome ranking has something to rank on. Policy only — the signed POST is
// on the transport. Default OFF behind `JACK_SAGE_OUTCOME_RANKING`.
pub mod outcome;

// The REPLACES write audit (#456): a debug-only JSONL of accepted write ids, forwarded
// replacements, and read-back observations. Data only — no verdicts or thresholds.
pub mod write_audit;

// The held-write outbox (#125): a write the one-per-user signing fence never released is spooled
// to disk and resubmitted later, so concurrent sessions cannot silently lose a memory. Default
// OFF behind `JACK_SAGE_OUTBOX`.
pub mod outbox;

pub use client::{SageClient, SageError, SageTransport, StagedCommit};
pub use hooks::{
    HookedSage, StopReport, RECENT_MEMORIES_DEGRADED, RECENT_MEMORIES_HEADER, RECENT_MEMORIES_NONE,
};
pub use request::{
    BacklogRequest, MemoryType, RecallRequest, RecallScope, ReflectRequest, RememberRequest,
    TaskRequest, TaskStatus, TurnRequest,
};
pub use response::{
    MemoryRecord, RecallEnvelope, RecallOutcome, RecallStatus, StagedRecord, MEMORY_SENTINEL,
};
pub use review::{
    is_unjudged_hold, DecisionReceipt, GateStatus, HeldItem, ReviewClient, ReviewDecision,
    ReviewQueue, REVIEW_DEFAULT_LIMIT, REVIEW_MAX_VISIBLE, REVIEW_QUEUE_PATH, REVIEW_ROUTE,
    REVIEW_SEGMENT, REVIEW_TIMEOUT, UNJUDGED_HOLD_REASON,
};
pub use submit_class::{
    action_for, classify_submit, SubmitAction, SubmitClass, HELD_ATTEMPTS, HELD_DELAY_MS,
};
pub use wire::{
    agent_domain, classify_owned_domains, configured_embed_target, configured_rerank_target,
    domain_for_memory_type, ensure_agent_domain_owned, ensure_agent_key, evidence_enabled,
    evidence_enabled_from, facts_domain, federation_scope, federation_scope_from,
    governance_targets, observations_domain, reassign_payload, recall_dedupe_enabled,
    recall_dedupe_enabled_from, recall_domains, recall_request, replaces_enabled,
    replaces_enabled_from, scoped_recall_requests, signed_message, split_base_domain, split_domain,
    tasks_domain, DomainOwnership, DrainTally, EmbedRequest, EmbedResponse, Enrollment,
    HttpSageConfig, HttpSageTransport, MemoryQueryRequest, OwnershipAnswer, RecallLane,
    RemoteRerankTarget, ReplacementDecider, ReplacementOutcome, SageSigner, SignedHeaders,
    WireFiltered, WireMemoryRecord, WireQueryResponse, AGENT_DOMAIN, AGENT_ME_PATH,
    CHALLENGE_SUFFIX, DASHBOARD_HEALTH_PATH, DEFAULT_UNGROUNDED_CONFIDENCE, DOMAIN_REASSIGN_PATH,
    DOMAIN_REGISTER_PATH, EMBEDDING_BASE_ENV, EMBED_DOWN_ENV, EMBED_PATH, EMBED_URL_ENV,
    EVIDENCE_ENV, EVIDENCE_PATH, FACTS_LEAF, FEDERATION_DISABLED_REFUSAL, FEDERATION_ENV,
    FEDERATION_TRANSPORT_DISABLED_REFUSAL, HELD_STATUS_FILTER, HYBRID_PATH, LESSON_LIST_LIMIT,
    MAX_EVIDENCE_BYTES, MEMORY_PATH, OBSERVATIONS_LEAF, OBSERVED_EMBEDDING_PROVIDER,
    OBSERVED_MIN_CONFIDENCE, OBSERVED_STATUS_FILTER, OBSERVED_TOP_K, PROVIDER, QUERY_PATH,
    RECALL_DEDUPE_ENV, RECALL_MODE_HYBRID, RECALL_MODE_KEYWORD, RECALL_MODE_SEMANTIC,
    REGISTER_PATH, REPLACEMENT_POLL_MS, REPLACES_ENV, SUBMIT_PATH, TASKS_LEAF,
};
