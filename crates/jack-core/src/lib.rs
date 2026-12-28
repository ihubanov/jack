//! # jack-core — the agent core
//!
//! The agent loop lives here: prompt → provider stream → tool calls → results →
//! repeat, until a stop condition holds (plan §5). It is the conductor, not the
//! orchestra — it owns turn/stop logic and context assembly, and reaches outward
//! through seams it does not own:
//!
//! - **models** via [`jack_provider::Provider`] (this crate's one hard dependency);
//! - **tools**, **permissions**, and **Ui** via their own crates, wired in at M1+.
//!
//! Keeping those as seams (rather than this crate depending on each of them now) is
//! deliberate: it lets the core, the tool runtime, and the TUI proceed in parallel
//! worktrees without serializing on one another (plan §11, "contract-first").
//!
//! ## Subagents and teammates
//!
//! [`agents`] adds the `Agent` tool (spawn a child with its own context and tool allowlist)
//! and [`team`] adds teammate addressing — the file-based inbox `SendMessage` routes to.
//! Both are built from `docs/spec/agents/` + `conformance/fixtures/agents|peer/`; the
//! subagent execution round-trip is explicitly not observation-backed (spec §4) and is
//! Jack's own design over the observed report-back statement. See `docs/provenance/agents.md`.
//!
//! ## Clean-room note
//!
//! The turn engine, stop conditions, and context assembly are Jack's own design (§5); the
//! agent/team surface reproduces only observed behavior and cites its fixtures in-code.

#![deny(missing_docs)]

mod agent;
// The prompt ASSEMBLER (P-01/P-02/P-13): ordered named sections + the static/dynamic cache boundary.
pub mod agents;
// #441: the child progress bound — two judge-free hard caps (wall clock, total tool calls) checked
// at every tool-round boundary of a sub-agent run, with one no-tools write-up turn on trip. The
// outer wall ABOVE the #373 read budget: it bounds every child, including a read-only one.
//
// Public because [`TurnOutcome::ChildBound`] carries a [`child_bound::Bound`]: whoever assembles the
// child's report calls [`child_bound::Bound::note`] to append the PARTIAL note, and names where the
// text went with a [`child_bound::Partial`]. The cap arithmetic itself stays `pub(crate)`.
pub mod child_bound;
/// #820 (cause A, the mechanical half): the completion claims a run's own call log can settle — a
/// push that landed, a file that was written, a command that passed. Read by the stop gate before
/// the subjective arm can pass a turn on the model's own word. Pure and synchronous: no clock, no
/// lock, no judge, so every arm is reachable by calling `gaps` directly.
pub mod claims; // #711 S1: the companion's observation bus — the tap that sees every agent, and the bounded,
                // lossy channel behind it. OBSERVATION ONLY: it records, logs, and acts on nothing, so it cannot
                // move a pass or a timing figure. Off unless `JACK_COMPANION` says otherwise, and the tap is only
                // installed by a caller that built a bus. See the module docs for the two invariants (never on the
                // critical path; every event attributed) and for why S1's read-out is coverage, not an A/B.
pub mod companion;
// #711 S3: the companion's trigger evaluator and the two actions it may take — an advise note, or
// one directive a turn. The trigger list is closed (T1/T2/T3/T5; T4 is S4's), silence is the
// default, and the answer is never touched: nothing here interrupts. Judged on the bus consumer
// thread so the turn loop never waits. See the module docs for the once-per-trigger and
// one-steer-per-turn rules and for the evidence seams T2/T3/T5 are bounded by.
pub mod companion_steer;
// #711 T2 / #696: the call identity T2 is blind without. The steer bus carries no call input, so
// T2 can only ever see a repeat of the same *tool name*; this reduces a call to tool + canonical
// input and calls a re-read or a re-run waste only when nothing changed in between. Pure and
// synchronous — no bus, no clock, no lock — so every arm is reachable by calling `note` directly.
// Kept out of `companion_steer` itself so it does not collide with S4. See the module docs for the
// no-intervening-change rule and for the bounds of the mutation scan.
pub mod companion_identity;
// #604 stage 2: the cwd snapshot and the after-turn diff — OBSERVATION ONLY. It produces the list
// of paths a turn left new or changed in the cwd (the candidate list the Hunch judge and the move
// step will consume); it moves nothing, classifies nothing, and is off unless `JACK_CWD_SNAPSHOT`
// says otherwise. See the module docs for the exclusion policy that keeps Jack's own bookkeeping
// out of the list.
pub mod cwd_snapshot;
// #604 stage 3: the Hunch deliverable-or-not judge and the move of non-deliverables into the session
// scratch directory — the ACTING half, behind `JACK_CWD_JUDGE`, DEFAULT OFF until its A/B shows zero
// false moves. It consumes stage 2's candidate list; it classifies each path three ways and only a
// confident "no" moves anything. See the module docs for the verdict bands and the move guards.
pub mod cwd_deliverable;
// §4.4 (#543): the degenerate-reply detector — the six classes the operator ruling names, with
// the thresholds this crate pins. The loop owns the discard/retry/stop; this module only classifies.
pub mod degenerate;
// #592: the deliverable check — the prompt's EXPLICIT deliverables (named output paths, their
// stated formats, "leave no leftover files in X") extracted once, then checked against the
// WORKSPACE when the turn ends, blocking the ending on what is missing. The only thing in
// the tree that looks at the DISK rather than the call log, which is why it can catch the #711
// shape the stop gate and A.4 both miss: a run that ends verified having written nothing. Always
// on for a headless run (the switch went in #822), headless only, and it never runs a graded test.
pub mod deliverable_check;
// #725: the empty-stream counter — how often a turn's stream ended with no content and no stop
// reason, and how many such turns an equally empty retry stranded. The loop already discards and
// retries (§4.4); this module is only the NUMBER, so a stalled lane leaves evidence behind.
pub mod empty_stream;
// #805: evidence tags — before the final report goes out, the figures in it (sizes, counts,
// percentages, ETAs) are extracted and each is checked against the run's OWN tool results. A figure
// a result states, or a plain derivation of two that do, is `measured`; anything else is `carried`
// and is marked inline, which is what replaces one blanket "unverified" footer — that footer
// disclaims the prose as a whole, so a reader cannot tell which figure in it was read off a tool.
// Two figures about the same quantity that disagree earn ONE judge question and ONE steer to
// reconcile, because three numbers for one thing means at most one of them can be right. Code
// counts, the judge only answers the contradiction, and nothing from recall or an earlier turn is
// evidence. Behind `JACK_EVIDENCE_TAG`, DEFAULT OFF, headless only.
pub mod evidence_tag;
// #658: the bounded corrective rounds after a tool call whose ARGUMENTS did not parse, and the
// bounded wording each round carries. Separate from `degenerate` because this fault is repaired by
// telling the model what was wrong, not by discarding the reply and re-asking blindly.
pub mod malformed;
// §7 (#305) progressive tool disclosure: the per-turn advertised-set seam. The catalogue
// mechanics live in `jack-tools`; core only decides what one turn sends.
pub mod deferred;
// The dynmem fold's live wiring (#220 slice 2): the request-side recall source the CLI arms the
// agent with. The fold policy itself lives in `jack-dynmem`.
pub mod dynmem;
// #610 Stage 1 (#609 §2): the persisted task graph now lives in the `jack-graph` crate, so the
// on-disk format has exactly one definition shared by this crate and `jack-tools` (RFC #609 §4).
// Core depends on it and imports `jack_graph::{Graph, Journal, ...}` directly — there is no
// re-export, so a reader looking for the format type finds it in one crate.
// #611 Stage 2 (#609 §3, §6): the branch-triggered planner split, its debounce, the quiet-check,
// and the stagnation detector. WIRED into `agent.rs`'s turn loop. The decision half here stays
// pure; the spend half is `planner_spend`, the `PlannerSplit` implementor the loop needs.
//
// Stage 2 is COMPLETE as a seam but still INERT in production, and that is honest rather than a
// gap in this crate: the loop needs a `jack_graph::Journal` to read a frontier from, and the one
// production journal is #610 Stage 1's (`SessionStore::graph_path` + `register_with_journal`),
// which installs and resumes the todo list. Until that lands, `with_graph_journal` is `None` in
// production and the gate decides nothing. Its switch is the graph pilot's, `JACK_GRAPH`, which
// is ON by default (#609); `JACK_GRAPH=0` turns the whole pilot off.
pub mod planner;
// #764 item 5: the soft half of the poll-loop floor — one line, once per run, when the model
// hand-writes a `for ... sleep ... grep` loop in Bash. The hard half is `jack-perm`'s floor,
// which refuses the loop outright when `policy.builtin_redirect` is armed (the default); this
// is the arm for when the loop runs anyway. Default OFF (`JACK_POLL_NUDGE`).
pub mod poll_nudge;
// #611 Stage 2: the real planner inference. `planner` owns *when* a planner turn is spent; this
// owns *what it does* — one bounded, tool-less model call that re-plans a branched frontier.
pub mod planner_spend;
// #612 Stage 3 (#609 §5): offer the graph's ready subtasks to a worker pool. Same posture as
// `planner` above — CALLABLE BUT UNWIRED: a pool's WIDTH is computed per frontier (how many ready
// subtasks are mutually independent, capped by `JACK_GRAPH_MAX_WORKERS`, default and ceiling 8), so
// a plan that declares no disjoint write sets runs one worker — the single-executor path. Whether a
// pool runs at all is the SAME one switch the planner uses, so the two halves can never disagree
// (#609). The claim directory, journal and per-subtask executor
// are parameters, so the loop that calls it is `#610` MR 5's to land.
pub mod graph_workers;
// #942: was this call's round admitted by the operator's ctrl+k? Task-scoped, not thread-scoped,
// because the answer migrates across an `await` on the multi-threaded runtime.
pub mod keyed_round;
// #977: the done-row report — what a finished pooled subtask found, folded back to the lead on the
// round it ended in, in the same class a background helper's report already takes.
pub mod done_rows;
// #515: the reply-language guard — Hunch judges every assistant text turn before it is shown or
// saved, and a wrong-language turn is redone once. The anchor states the language; this enforces it.
pub mod language_guard;
// #615: the session-language pin — the PREVENTIVE half of #515. [`language_pin::detect`] names the
// script of one text by Unicode block, and [`language_pin::pin`] takes the majority of the user's own
// messages (ties to the most recent, an explicit language winning outright), so the caller can
// restate the language at the tail of the request where nothing outranks it. Pure code: no model
// call, no network, and no env read — the configured language arrives as a parameter.
pub mod language_pin;
// #661: the exit-path observation. One line per exit stage, one per hold-loop heartbeat, one per
// judge call — all through the debug sink, all after the step they name has returned, so this module
// can never change when a step runs, how long it waits, or what the run exits with.
pub mod exit_stage;
// #829: WHY a run ended, recorded at the first point it is knowable — a `jack-exit: cause=` line
// and a per-session record the next start reports once. The stage timings above say where the exit
// spent its time; this says what started it. Both are observation only.
pub mod exit_reason;
// §11.5 auto-dispatch (#303 S1): the turn-start decision, the armed directive, and the optional
// enforcement gate. Harness-side only — the model writes every brief.
pub mod dispatch;
// #756: the data-egress policy for `SendMessage` to an uncleared peer — one whose conversation
// reaches a hosted model API, so what is written to it leaves the machine. Per-project settings
// choose `deny` or `warn`; the default is `warn` (operator item 4).
pub mod egress;
// #702: never send an effort level a model has just rejected. Reads the supported set out of the
// provider's own message, maps to the nearest accepted level, and remembers it per model.
pub mod effort;
// #515: bound one oversized item in the folded tail. The whole payload is spilled to disk and the
// cut is named in the model's text, so a request over the window is never also a silent cut-off.
mod elide;
// #548: prompt-too-long recovery — classify the context-limit rejection, parse the token gap,
// narrow the REQUEST through the ladder, and retry exactly once. No compaction, collapse or snip
// appears on this path (the operator ruled H-04 `WONT`).
mod too_long;
// The lifecycle-hook firing seam (#174 / umbrella #256): the call path from the agents runtime
// into `jack-hooks`, which had no caller outside its own tests.
pub mod hooks;
// #572 §5: the LIVE model transport behind the `prompt` hook kind. Kept out of `jack-hooks`
// (which depends only on serde), so the kind's contract and its provider both stay where their
// dependencies already are — the same split `http::StdHttpTransport` uses.
pub mod hooks_prompt;
// #572 §5: the `agent` hook kind's request path. The CONTRACT lives in `jack_hooks::agent`; this
// module holds the refusing default every non-CLI caller arms, and the real driver (a tool-using
// sub-run) lives in `jack-cli`, where the provider, tool set and runner already are.
pub mod hooks_agent;
// §13 memory capture at turn/task completion (#303 S2): the record shape and the fail-soft write
// path. The transport is a caller-supplied sink; the core never depends on the memory crate.
pub mod memory;
// #564: the operator's resident-memory ceiling. A session already near its ceiling refuses new
// sub-agents instead of multiplying itself until the kernel kills it. Off unless configured.
pub mod mem_ceiling;
// #326: the ONE poison-recovery policy for locks on shared session state. Every acquisition
// goes through `MutexExt::lock_ok`; a panicking holder degrades its thread, not the session.
mod mutex;
// #876: the inbound peer inbox — every delivered peer message becomes its own item with its own
// identity and state (`new -> receipted -> answered`), so a mid-turn message is judged as separate
// work instead of being tested against the turn's own goal and dismissed as a repeat of it.
pub mod peer_inbox;
pub mod prompt;
// #381: the enforcement half of the "Stop, or keep watching" discipline — a deterministic
// detector for a turn that ends by promising a resume nothing will wake it for.
pub mod promised_resume;
// #596: a headless run has no reader to answer "go on", so a turn that announces work and makes no
// call would end the run having done none of it — detected here, bounded, headless only.
pub mod narration;
// #640: the built-in reasoning agent's CODE half — the checks, the removal rule, the precedence
// order, the matching selection, the bounds and the counters. Off by default (`ReasoningSettings`),
// and it makes no model call: the transport half is a separate slice.
pub mod reasoning;
// #318 (fix E): the reasoning ladder's retrospective STOP evidence — a normalized situation
// signature, the fixable/dead counts behind it, and the refuse-a-give-up / swap-a-dead-action
// verdict. Pure and disk-only: it makes no model call and is armed separately (`stops`).
pub mod reasoning_stops;
// #640: the REAL embedding similarity for the reasoning agent's lesson ranking. [`reasoning::Similarity`]
// declares the seam and ships [`reasoning::TokenOverlap`] as a stated stand-in; the maze instrument
// check may not run on a stand-in, so this module ranks through Jack's gateway `POST /v1/embeddings`
// (the wire `jack-dynmem` owns). Failure is loud — every fault is an `Err` naming it, never a
// fabricated score and never `Ok(vec![])`. Not wired into any Jack choice point.
pub mod lesson_embed;
// #706: the dense transcript tier's OFF-PATH embedding worker. Local transcript recall was
// structurally sparse (every `embed_one` returns `None`, so every fold recorded
// `recall_path=keyword_only`) because the `RecallDeps` seam is synchronous and the embedder is
// async. This module is the missing middle: a background worker that turns text into a vector
// without the request thread ever waiting for it (#696's two-budget rule). Default OFF
// (`JACK_TRANSCRIPT_DENSE`), fail-open, and — unlike a silent degradation — counted, so an armed
// but inert tier is visible as `failures`/`refreshes` rather than as a mystery (#322).
pub mod transcript_dense;
// #430(3): scrub token-shaped strings from a tool result before it reaches the transcript.
pub mod redact;
// #791: the diagnostic-line seam. Raw `eprintln!` from a layer below the renderer paints over the
// TUI's alternate screen and needs Ctrl+L, because ratatui never repaints cells its buffer did not
// change. `diag::emit` debug-logs the line and then routes it to a session notice when a TUI is
// live, falling back to stderr where stderr is a real log (headless `-p`, tests).
pub mod diag;
// #680 W1: the repeat nudge — a call re-issued identically with no edit or write since its last
// run is annotated with what it answered the first time. Never blocks the call. Default OFF
// (`JACK_REPEAT_NUDGE`), because the arm measured 46 of 50 such repeats SUCCEEDING, which is
// exactly why the errors-based stall detector never saw them.
pub mod repeat_nudge;
// #680 Lever B: the per-round thinking policy — reasoning ON everywhere but a plain continuation.
pub mod think_policy;
// #794: skill/agent routing ENFORCED IN CODE — the model judges, code counts. Code decides WHEN,
// an embedding ranking plus ONE judge call picks WHICH, and code ACTS: it loads the skill (or
// states the agent directive) itself, then refuses the first shell call that re-implements a
// skill already loaded, handing that skill over in the same result (#778's shape). Supersedes
// #744's prompt rule; default OFF (`JACK_ROUTE_ENFORCE`) because the arm has to be A/B'd against
// that prompt-only control before it can ship on.
pub mod route;
// #373: the sub-agent read budget — one nudge to produce after too many reads without an edit.
// Public since #863, which needs [`read_budget::shell_write_paths`] as the shared "did this shell
// call write" question rather than growing a second parser of its own.
pub mod read_budget;
// #339: the per-turn read ledger — the record of ranges read this turn that survives the fold.
mod read_ledger;
// #434 cause 2: the per-turn progress ledger — the commands and writes this turn already ran,
// surviving the same fold. #606's stagnation detector folds the same `ActionEvidence` the ledger
// renders, so the detector and the ledger can never disagree about what "the same action" means.
mod progress_ledger;
// #407: the per-turn findings ledger — the conclusions, values and line refs the turn established,
// surviving the same fold. The read and progress ledgers record WHICH file was read and WHICH
// command ran, never what was concluded from them, so the fold left the model with no way to
// recall its own findings and it re-read the same files over and over.
mod findings_ledger;
// #407: the per-turn report ledger — the background subagent/shell reports the turn has already
// received, rebuilt from the live transcript so a fold that evicts the message they arrived in
// cannot make the model re-derive the work state a report already carried.
mod report_ledger;
// #774: the per-USER-TASK re-plan budget, the refusal to re-plan over an unfinished step, and the
// stall latch. The planner's two injection sites both spend from it; before this the only bound was
// `agent`'s per-RUN `PLANNER_TURNS_MAX`, which is about model calls and not about interruptions.
mod planner_budget;
// #547: the fixed-overhead preflight — what every request carries before the conversation, summed
// and compared against the model window BEFORE the request is sent, so an overhead that alone
// cannot fit fails loudly instead of being sent.
pub mod preflight;
// #675: the per-request token ledger — one append-only JSON line per model request, saying what
// that request carried by source and how big the full history was beside it. This is the
// measurement the dynamic-memory claim was missing; nothing reads the file back.
pub mod token_ledger;
// Parity gap #2 (#572 / #576): auto-background — a foreground sub-agent that outlives a threshold
// moves to the background while its lead keeps its turn, and the report arrives on the existing
// background-child channel. `promotion::Thresholds` pins §11.3's numbers with the operator
// overrides, and `promotion::race` hands back the still-suspended run so a handed-over run
// continues at the await it reached instead of restarting.
pub mod promotion;
// #604: the session scratch directory and the `TMPDIR` enforcement that points every tool process
// at it. Stage 1 is the resolver plus the flag; the after-turn move/diff is a later stage.
pub mod scratch;
// #886 ask 2: the session notices when its own scratch leaf grows large — a bounded walk on the end
// of a shell call, at most once a minute, warning only and never deleting.
pub mod scratch_growth;
// #807: the self-correction **switch** — OFF by default; an explicit truthy
// `JACK_SELF_CORRECTIONS` turns persistence of a self-correction on. The polarity is
// `cwd_deliverable`'s: unset means off.
pub mod self_corrections;
// #807: the per-reply detection cap, re-exported where the detecting call site reads it.
pub use self_corrections::SELF_CORRECTIONS_MAX_PER_TURN;
pub mod session;
// #957 A: the situation KEY — the closed `tool/class/family` token that replaces prose as the thing
// a lesson matches on. Written by code where the class is typed, never parsed out of a `when`.
pub mod situation_key;
// #957 D: the KIND of the call after a failure — the other half of the counted pair, and the reason
// the count is not circular: the kind says what the agent did, the row counts that call's own result.
pub mod call_kind;
// #957 acting half: the counts TURNED INTO ONE LINE at the recovery seam — the bar, the plain
// wording and the table behind `jack lessons --bad`. Arithmetic only, no model call, and off behind
// its own switch so the A/B keeps both arms.
pub mod count_advice;
// #680: the terminating stall arm — a run whose rounds stop changing anything is ENDED rather
// than left to loop. Deliberately separate from `planner`: a stall signal is not a planning
// decision, and treating it as one is how #606's detector came to spend more calls instead of
// stopping. See the module docs for the switch (`JACK_STALL_TERMINATE`, OFF by default).
pub mod stall_terminate;
mod stop;
// The child task registry (#303 S1): a spawned child is evidence a directive string is not.
pub mod tasks;
pub mod team;
// #480: the ambient cancellation signal a blocking tool call polls (see the module docs).
pub mod tool_cancel;
// #680: why a tool call failed, as a bounded class for the `--debug` `tool-call` line — the missing
// piece that made the benchmark's error share unclassifiable.
pub mod tool_failure;
// #680 fix 2: the one-time, bounded inventory of the tools this environment actually has — the
// other half of naming a missing tool on `exit 127`. Off unless `JACK_MISSING_TOOL_HINT`.
pub mod tool_inventory;
// #431: the team LIFECYCLE tools (`TeamCreate`/`TeamDelete`) beside the addressing they feed — a
// team is the `teams/<name>/` directory the inbox above already writes into.
pub mod team_tools;
pub mod testing;
// Shared `cfg(test)` fixtures: one process-wide debug-sink install for every unit test that needs
// log lines (#327).
#[cfg(test)]
pub(crate) mod test_support;
// §10.2 turn-end verification gate (#303 S3): the three axes, the confirm pass, and the one
// verified bit the memory tier commits on.
pub mod verify;

pub use agent::coalesce_user_prompts;
pub use agent::is_harness_block;
pub use agent::next_queued_seq;
pub use agent::queued_seq_now;
pub use agent::{
    provider_failure_detail, render_brief_header, tool_output_may_taint, Agent, AgentConfig,
    CompletionNotification, EmptyTurn, NotificationChannel, PromptOrigin, PromptQueue, QueuedImage,
    QueuedPrompt, ReportFold, RunCounters, RunResult, SpawnHandle, SpawnKind, StopGateRecord,
    StopGateTally, ToolOutput, ToolRunner, TurnObserver, TurnVerdict, UsageTotals, BRIEF_TOOL_NAME,
    EMPTY_ESCAPE_ROUNDS, EMPTY_EXHAUSTED_BUDGET, EMPTY_RECOVER_ROUNDS, EMPTY_REFIRE_CONSEQUENCE,
    EMPTY_REFIRE_MAX, EMPTY_REPLY_RETRY_MAX, EMPTY_SILENCE_BUDGET, EMPTY_TRANSPORT_BUDGET,
    EMPTY_TRANSPORT_RECOVERIES_MAX, FOLD_MARKER, JACK_SYSTEM_PROMPT, LEAD_OWNER,
    REFUSAL_REGRANTS_UNDECLARED, SHELL_REPORT_MARKER,
};
pub use agents::{
    agent_name_as_skill, agent_tool_definition, agent_type_line, agent_type_refusal,
    agent_types_reminder_message, agent_types_reminder_text,
    agent_types_reminder_text_with_plugins, agent_types_section, agent_types_section_for,
    agent_types_section_with_plugins, asks_for_change, ensure_agent_types_reminder,
    ensure_agent_types_reminder_with, ensure_agent_types_reminder_with_capped,
    is_agent_types_reminder, is_read_only_subagent, is_read_only_subagent_resolved,
    outside_project_note, outside_project_writes, plugin_agent, plugin_agent_type_line,
    render_tool_allowlist, skill_name_as_agent, spawn_model, subagent_definition,
    subagent_own_prompt, subagent_system_prompt, subagent_system_prompt_resolved, subagent_trailer,
    tool_allowlist_resolved, with_note, write_set_violation, AdoptedJob, AgentToolRunner,
    BackgroundDispatcher, BackgroundJob, ChildAgentFactory, ChildToolObserver, DispatchError,
    Isolation, ModelChoice, PermissionMode, PluginAgent, SpawnedAgents, SubagentDefinition,
    SubagentRunner, SubagentSpawner, SubagentSpec, SubagentSpecError, ToolAllowlist,
    AGENT_TYPES_POINTER, AGENT_TYPES_REMINDER_HEADER, BACKGROUND_RELAY_PROMPT,
    EXPLORE_SUBAGENT_PROMPT, FALLBACK_SUBAGENT_PROMPT, FIND_AGENTS_TOOL_NAME,
    GENERAL_PURPOSE_SUBAGENT_PROMPT, INCIDENT_DEBUG_SUBAGENT_PROMPT, INCIDENT_DEBUG_WHEN_TO_USE,
    MAGIC_DOCS_SUBAGENT_PROMPT, MAGIC_DOCS_WHEN_TO_USE, PLAN_SUBAGENT_PROMPT,
    PLUGIN_AGENT_ORIGIN_TAG, RUNBOOK_DEPLOY_SUBAGENT_PROMPT, RUNBOOK_DEPLOY_WHEN_TO_USE,
    SAGE_FEDERATION_WHEN_TO_USE, STATUSLINE_SETUP_SUBAGENT_PROMPT, STATUSLINE_SETUP_WHEN_TO_USE,
    SUBAGENT_TYPES, TEST_WRITER_SUBAGENT_PROMPT, TEST_WRITER_WHEN_TO_USE,
    VERIFICATION_SUBAGENT_PROMPT, VERIFICATION_WHEN_TO_USE,
};
pub use deferred::{ToolSelection, ToolSelector};
pub use dispatch::{
    decide, directive, DispatchDecision, DispatchMode, DispatchReason, DispatchSettings,
    DispatchState, DispatchTurn,
};
pub use memory::{
    MemoryCapture, MemoryKind, MemoryRecord, MemorySink, TurnCommit, MEMORY_NUDGE,
    MEMORY_UNAVAILABLE_NOTICE,
};
pub use mutex::MutexExt;
// #756: the data-egress policy for `SendMessage` to an uncleared (leaves-the-machine) peer.
// Jack's own design — see `docs/provenance/peer/756-peer-egress.md`.
pub use egress::{
    decide as egress_decide, resolve_policy as egress_resolve_policy, EgressDecision, EgressPolicy,
    TargetClass, EGRESS_SETTINGS_KEY,
};
pub use redact::{redact_secrets, redact_tool_output};
pub use stop::{StopCondition, TurnOutcome, WaitingOn};
// #441: the lead-facing half of the child progress bound. [`TurnOutcome::ChildBound`] carries a
// [`child_bound::Bound`]; whoever assembles the child's report calls [`child_bound::Bound::note`]
// to append the PARTIAL note, and names where the text went with a [`child_bound::Partial`].
pub use child_bound::{Bound as ChildBoundNote, Partial as ChildPartial};
// #960: the lead-facing line for a helper ended by its own read-only fence. The background path
// assembles its note beside the bound one, so the function is exported rather than inlined.
pub use agents::fence_note;
pub use tasks::{
    stop_worker_tool_definition, task_output_tool_definition, task_stop_tool_definition,
    CancelToken, StopWorkerRunner, TaskEntry, TaskOutputRunner, TaskProgress, TaskRegistry,
    TaskStatus, TaskStopRunner,
};
pub use team::{
    list_peers_tool_definition, render_inbox_for_turn, send_message_tool_definition, Address,
    ChildMessageRunner, Clock, DeliveryReceipt, FixedClock, SendMessageRunner, SystemClock,
    TeamInbox, TeamMessage, TeammateBus, UdsTransport, DEFAULT_SENDER, DEFAULT_TEAM,
    LIST_PEERS_TOOL_DESCRIPTION, LIST_PEERS_TOOL_NAME, MAX_INBOX_ENTRIES, SEND_MESSAGE_TOOL_NAME,
    UDS_RECEIPT_TIMEOUT_SECS,
};
pub use team_tools::{
    team_create_tool_definition, team_delete_tool_definition, DeleteOutcome, TeamMember, TeamStore,
    TeamToolRunner, TEAM_CREATE_TOOL_DESCRIPTION, TEAM_CREATE_TOOL_NAME,
    TEAM_DELETE_TOOL_DESCRIPTION, TEAM_DELETE_TOOL_NAME,
};
pub use verify::{StopVerdict, ToolCall, VerificationSettings};
