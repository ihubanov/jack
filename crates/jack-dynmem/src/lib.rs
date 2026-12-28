//! # jack-dynmem — the dynamic-memory **transcript tier**
//!
//! This crate is the storage-and-ranking half the virtualization tier sits on:
//!
//! - [`embed`] — the **embedding client** ([`embed`]): an OpenAI-compatible `POST /v1/embeddings`
//!   read through Jack's own knobs `JACK_EMBED_URL` / `JACK_EMBED_MODEL`
//!   ([`jack_config::env_first_set`]), plus [`embed::cosine`]. **Fail-open**: absent config,
//!   unreachable endpoint, a non-2xx, a timeout, or a shape mismatch all return `None` — never an
//!   error and never a failed turn.
//! - [`hybrid`] — pure BM25 + Reciprocal Rank Fusion, the sparse signal that lets a lexically
//!   strong chunk surface past the dense ceiling.
//! - [`vector`] — the on-disk [`vector::VectorStore`] (JSONL chunks), whose search fuses the dense
//!   ranking with the sparse one — or, when the embedding is unavailable, falls back to the sparse
//!   (**token-overlap**) ranking alone. That fallback is the embedding tier's degradation path: an
//!   embed miss degrades recall quality, it does not break the session.
//!
//! The store is **embedding-agnostic**: callers pass vectors in, so the whole tier is unit-testable
//! against fixture vectors with no network.
//!
//! [`debug`] is the tier's **observability** half (#225): a diagnostic sink that is a *file* from
//! the start (never stdout/stderr — a ratatui TUI owns the terminal), gated by one flag, with the
//! observed record shapes (`[thread] sid=/tid=`, `recalled:`, `sufficiency:`, `FOLD`).
//!
//! [`thread`] is the **active-thread tier** (#221, flag `JACK_DYN_MEM_THREAD`, default **ON**): a
//! cheap judge pins the user's own objective-defining turns **verbatim**, a second check supersedes
//! completed ones, and the set — capped at [`thread::MAX_PINS`] — is injected **first** in the
//! recalled-memory attachment. Two requirements are in the contract from the first commit:
//! pins are retired on a **topic switch or abandonment** (not only on
//! same-topic completion), and the cap **evicts by relevance** — anchor the newest and most
//! cue-relevant, drop the oldest untouched. A pin the reply **resolved** is not deleted: it moves to
//! a capped, **verbatim** done ledger ([`thread::done_ledger`], `thread://done`) injected after the
//! live pins and framed as delivered. Fail-open: an unreachable judge is a quiet no-op.
//!
//! [`judge`] is the **judge client** (#221/#224) the thread tier's two checks call: a
//! `POST <url>/v1/judge` carrying a shared context and a map of yes/no checks, answered by
//! `{ results: { id: { p_yes } } }` (v2.1.0 keeps `p_yes` and adds `answer`/`probability`/
//! `reasoned`; the parser accepts both). It reads Jack's own knobs (`JACK_JUDGE_URL` / `_MODEL` /
//! `_API_KEY`) and defaults the URL to the judge service's loopback address. **Fail-open** on every
//! path — unreachable, non-2xx, timeout, or an unreadable shape all return `None` (don't act), so
//! the tier degrades to a quiet no-op rather than an error on the turn path.
//!
//! [`thread_judge`] is the **live judge** (#221) that adapts the tier's sync [`thread::ThreadJudge`]
//! onto that async client: [`thread_judge::pin_check`] / [`thread_judge::switch_check`] answer check
//! 1, [`thread_judge::retire_check`] answers check 2 (one check per pin, batched into a single
//! request), and [`thread_judge::HttpThreadJudge`] maps the calibrated `p_yes` back to the tier's
//! [`thread::Objective`] and retired ids. The check strings are **provisional**; the mechanism is
//! the deliverable and the wording is flagged for the operator.

#![deny(missing_docs)]

/// #303 S2b — the **active-turn shadow**: the mid-turn memory-writer record, replaced
/// atomically per phase and discarded at the turn boundary.
pub mod active;
/// #807 — **self-corrections**: deterministic detection of a reply that corrects an earlier
/// claim, the per-thread correction ledger that rides every fold, and the text-level
/// suppression of a superseded claim on the recall path. No model call and no store schema
/// change: a correction carries its own subject in its text, so suppression is a pure pass
/// over recalled strings.
pub mod corrections;
pub mod debug;
pub mod done;
/// #303 S4 write side — typed edges on warm-store chunks (§13.7 capture-side classification).
pub mod edges;
pub mod embed;
pub mod groups;
/// #545 layer 3: the **resolver** — redeeming a recall id back to the bytes it replaced, verbatim.
/// Same crate and same gating rationale as [`recall`]: no provider type appears here, so the
/// redeem path is unit-testable without the `provider-msg` adapter.
pub mod handle;
/// #699 stage 2 — the **memory hot set**: a turn-scoped, re-scored slice of what recall already
/// returned, so a *different* cue inside one turn need not pay the slow distinct search again. It
/// **replaces** the memo's contents rather than appending to them (the per-turn `injected` filter
/// would otherwise suppress it), and it is invalidated by the [`write_epoch`] counter so a write
/// this process can see is never hidden. Ships behind `JACK_MEMORY_HOTSET`, default off.
pub mod hot_set;
/// #562 piece C — the **Hunch capability-probe result cache**: one `hunch probe --json` per
/// `(backend_url, model, hunch_version)`, cached at `<config_home>/hunch-probe`, with the
/// invocation behind an injectable seam so a Hunch without the `probe` subcommand is a clean
/// [`hunch_probe::Unsupported`] rather than a failure.
pub mod hunch_probe;
pub mod hybrid;
pub mod judge;
/// #455: the debug-only request capture that unblocks the bundled-Hunch bump — one JSONL line per
/// `judge()` request, local-only and size-capped, written at the transport seam.
pub mod judge_capture;
pub mod judge_child;
/// #696 item 2 — one bounded **deadline** across every judged decision (`JACK_JUDGE_DEADLINE_MS`,
/// **default OFF**): each site asks for `min` of its own generous budget and the cap, so a judge
/// that only steers can no longer hold a turn for the full per-call timeout.
pub mod judge_deadline;
/// #562 piece B — auto-select the Hunch judge mode per LLM provider (flag
/// `JACK_JUDGE_PROVIDER_AUTO`, **default OFF**): pure classification, the (a)–(e) decision table,
/// the provider body/env fragments, and the admission bound the transport consumes.
pub mod judge_provider;
/// #562 point 6 — the **opt-in "verify my judge"** seam: run the bundled Hunch's own `qualify`
/// over the configured judge model and provider. Behind `JACK_JUDGE_PROVIDER_AUTO` and reached
/// only from the explicit command, never the turn path.
pub mod judge_qualify;
/// #252 — the **silent JSONL → index migration**: the one-migrator lock, the atomic `migration.json`
/// marker with its `verified` gate, the parity check and the free-space floor. Everything an operator
/// or the vitals row reads about a migration lives here, weighed against the read switch in
/// [`vector::open_vector_store_with`].
pub mod migration;
/// #556 — the **open file**: a session's *unfinished* objectives survive a restart as live pins,
/// while the done file keeps the finished ones context-only.
pub mod open;
/// #545: the **recall-by-id handle** — the turn's store of shed payloads plus the stable id that
/// redeems one. Ungated: `std`-only and names no provider type, so the mechanism is testable
/// without the `provider-msg` adapter.
pub mod recall;
/// #456 — the **REPLACES check**: the supersession decision, asked of Hunch before any record is
/// challenged. Pure verdict logic plus the batched three-check request; the four-call protocol
/// itself lives in `jack-sage`.
pub mod replaces;
/// #277: the resident-memory release (bounded in-memory tool-result payloads). The concrete
/// `jack_provider::Message` rewrite needs the `provider-msg` feature, like the fold adapter.
#[cfg(feature = "provider-msg")]
pub mod resident;
/// #555 §10 — the `WebSearch` A/B's judgement seam: **Hunch picks; code counts**. Holds the §4.2
/// attempt record and its §4.3 ordering invariant, §10.4's page-opened unit, and the §10.3/§11.7
/// vision-capability seam. Deliberately no browser and no HTTP client: everything here is a pure
/// function of a record list or of configuration, which is why §10's claims are testable without a
/// live Google (§9.1).
pub mod search_pick;
pub mod sqlite;
pub mod thread;
pub mod thread_judge;
pub mod vector;
pub mod virtualize;
/// #699 stage 2 — the **memory write epoch**: the one signal the hot set is invalidated by. A
/// process-global counter bumped by every write surface, so the agent's own writes and every
/// sub-agent's writes are visible (a child shares the parent's process). A **different lane's**
/// write, and the node's own auto-voter, are not: neither is observable here without a node-side
/// store revision, which this repo cannot ship. That gap is stated, not papered over with a TTL.
pub mod write_epoch;

pub use active::{
    shadow_key, CapturePoint, ShadowKind, ShadowLog, ShadowPhase, ShadowPin, ShadowRecord,
    ACTIVE_PREFIX, ACTIVE_SUFFIX,
};
pub use debug::{
    emit, fold_line, recalled_line, sink, sink_from, sufficiency_line, thread_line, truthy, TAG,
};
pub use done::{append_done, restore_done, DoneLog, DoneRecord, DONE_FILE_NAME, DONE_TEXT_CAP};
pub use edges::{classify_edges, Edge, Link, Relation, EDGE_CANDIDATES, EDGE_CAP, LINK_JACCARD};
pub use embed::{cosine, embed_config, embed_texts, EmbedConfig};
pub use groups::{
    head_line, render_groups, GroupCursor, GROUP_HANDLES_HEADER, HEAD_LINE_LEN, MAX_GROUP_REFS,
    MAX_OBJECTIVES, REFERENT_OVERLAP_TH, SUPPRESS_TURNS, SWITCH_MARGIN,
};
pub use handle::{
    looks_like_handle, malformed_id_message, redeem as redeem_recall, render_redeemed, Redeemed,
    RECALL_TOOL_NAME,
};
pub use hot_set::{
    cue_coverage, HotAdmit, HotMiss, HotSet, HOT_COVERAGE_FLOOR, HOT_SET_CAP, HOT_SET_TTL_MS,
};
pub use hunch_probe::{
    cache_root_from, cached_or_probe, classify as classify_probe_output, CommandProbe,
    InvalidateReason, NoProbeChild, ProbeCache, ProbeChild, ProbeKey, ProbeLookup, ProbeOutcome,
    ProbeRequest, ProbeResult, Unsupported, CACHE_DIR_NAME, CACHE_FILE_NAME, CACHE_VERSION,
    DEFAULT_PROBE_TIMEOUT_MS, MAX_ENTRIES, PROBE_ARGS,
};
pub use hybrid::{bm25_scores, build_index, rrf_fuse_scores, tokenize, Bm25Index};
pub use judge::{
    is_unsure, judge_config, judge_config_with, judge_request_body, judge_yes_no,
    judge_yes_no_outcome, main_route_request_body, parse_tool_answers, parse_yes_no_results,
    Effort, JudgeCall, JudgeConfig, JudgeMode, YesNoCheck, DEFAULT_JUDGE_TIMEOUT_MS,
    DEFAULT_JUDGE_URL, MAIN_ROUTE_PATH, MAIN_ROUTE_TOOL, UNSURE_HIGH, UNSURE_LOW,
};
pub use judge_child::{
    cold_window_ms_from, cold_window_ms_from_env, managed_config_value, managed_config_writable,
    managed_config_write_reason, resolve_child_ref, JudgeManifest, JudgeProvision,
    LibraryTransport, DEFAULT_SPAWN_TIMEOUT_MS, JUDGE_CHILD_MODE, JUDGE_COLD_WINDOW_MS,
    OFFLINE_REF_SENTINEL,
};
pub use judge_provider::{
    active_plan, chat_url_for, choose_mode, choose_provider, classify_provision, env_fragments,
    extra_body_for, max_top_logprobs_for, off_after_sample_failure, plan_for,
    provider_auto_enabled, provider_auto_enabled_from, provider_choice, provider_choice_from_env,
    provider_choice_with, register_probe_cache, register_probe_index, thinking_off_body,
    ActivePlan, AdmissionGate, AdmissionSlot, ChatUrlShape, HunchMode, JudgeDecision, Measured,
    OffReason, ProbeIndex, ProviderChoice, ProviderProbe, Provision, TokenLimitField, Unprobed,
    DEFAULT_AZURE_API_VERSION, DEFAULT_HOSTED_MAX_CONCURRENCY, DEFAULT_SELF_HOSTED_MAX_CONCURRENCY,
    HUNCH_CHAT_URL_ENV, HUNCH_CONSTRAINED_ENV, HUNCH_EXTRA_BODY_ENV, HUNCH_MAX_TOP_LOGPROPS_ENV,
    JUDGE_REASONING_BUDGET_TOKENS, PROVIDER_TOP_LOGPROBS_CAP,
};
pub use open::{append_open, remove_open, restore_open, OpenLog, OpenRecord, OPEN_FILE_NAME};
pub use recall::{
    is_recall_id, mint as mint_recall_id, RecallEntry, RecallError, RecallStore, RECALL_ID_PREFIX,
};
pub use replaces::{
    both_true_check, replaces_check, replaces_request, same_thing_check, should_replace,
    should_replace_via, BOTH_TRUE_ID, REPLACES_BAR, REPLACES_ID, REPLACES_TIMEOUT_MS,
    SAME_THING_ID,
};
#[cfg(feature = "provider-msg")]
pub use resident::{
    block_payload_bytes, evict_resident_payloads, message_payload_bytes, retained_payload_bytes,
    ResidentLimits, ResidentStats, DEFAULT_RESIDENT_BUDGET_BYTES, DEFAULT_RESIDENT_KEEP_RECENT,
    DEFAULT_RESIDENT_STUB_HEAD_BYTES, MIN_EVICT_BYTES, RESIDENT_EVICTED_TAG,
};
pub use thread::{
    already_live, done_ledger, falsy, format_resolved, groups_enabled, groups_enabled_from,
    inject_heads_first, inject_pins_first, log_pins, pin_body, rank_pins, standing_ledger,
    thread_enabled, thread_enabled_from, Objective, Pin, PinKind, ThreadJudge, ThreadParts,
    ThreadState, ThreadUpdate, UnreachableJudge, DEFAULT_STALE_TURNS, MAX_PINS, MAX_RESOLVED,
    PIN_ACK_MARKER, PIN_ACK_WIDTH, RESOLVED_HEADER, RESOLVED_WIDTH, STANDING_HEADER,
    THREAD_PIN_HEADER,
};
pub use thread_judge::{
    did_recall_suffice, did_report_back, head_check, live_judge_transport,
    live_judge_transport_with, live_judge_transport_with_model, live_thread_judge,
    live_thread_judge_with, live_thread_judge_with_model, objective_from_verdict, pin_check,
    report_back_check, report_back_from_verdict, reportback_enabled, reportback_enabled_from,
    retire_check, retired_from_verdicts, startup_smoke, startup_smoke_check, sufficiency_check,
    sufficiency_from_verdict, sufficiency_gate_enabled, sufficiency_gate_enabled_from,
    sufficiency_verdict, switch_check, topic_key, verdict_permits_fold, widen_limits,
    EndpointClass, HttpThreadJudge, JudgeHealth, JudgeOutcome, JudgeTransport, NoTransport,
    SessionJudge, SufficiencyVerdictKind, JUDGE_BAR, PIN_TIMEOUT_MS, REPORT_BACK_TIMEOUT_MS,
    RETIRE_TIMEOUT_MS, STARTUP_SMOKE_TIMEOUT_MS, SUFFICIENCY_BAR, SUFFICIENCY_TIMEOUT_MS,
    WIDEN_FACTOR,
};
pub use vector::{
    add_chunk, open_vector_store, open_vector_store_with, search, search_scoped, set_vector, size,
    unnamespaced_rows, Chunk, ChunkText, QueryVector, SearchHit, VectorStore,
};
pub use virtualize::{
    annotate_and_rank, bound_without_cue, chunk_candidate, combine_recall, cuelless_bound_enabled,
    cuelless_bound_enabled_from, delivered_after, fold_history, kept_tail_tokens, last_user_text,
    live_ask_index, live_step_start, plan_fold, qexpand_enabled, qexpand_enabled_from,
    recall_for_request, recall_for_request_anchored, recall_for_request_anchored_traced,
    resolve_cue, should_virtualize, split_at_safe, split_tail, split_tail_safe,
    tail_cut_for_tokens, tail_overflows, tail_token_count, trim_tail_to_cap, FoldCache, FoldLimits,
    FoldOutcome, FoldPlan, HistoryItem, NoRecall, RecallDeps, RecallOptions, RecallPath,
    RecallProvenance, RecallSource, RecalledItem, ThreadKey, WithDecisions, ASK_RESENT_FRAME,
    DEFAULT_BUDGET, DEFAULT_CAP, DEFAULT_CONTEXT_WINDOW, DEFAULT_DECISIONS_K, DEFAULT_TAIL,
    DEFAULT_TOKEN_CAP, DEFAULT_TRANSCRIPT_K, MIN_CHUNK_CHARS, PIN_CUT_CHARS,
};

pub use write_epoch::{epoch as write_epoch_now, note_write as note_memory_write};

// #268: the version parser, shared VERBATIM with `jack-tui` (#700) and with both build scripts — the
// file is `include!`d from each, so the value a marker records and the value `jack --version` prints
// come from one implementation rather than three that drift.
#[path = "../../jack-tui/src/version_from_tag.rs"]
pub mod version_from_tag;
