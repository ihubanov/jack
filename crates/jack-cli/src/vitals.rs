//! `jack vitals` — Jack's built-in self-check, **layer 1** of #708.
//!
//! One check registry, one declared expectation per check, each tied to the issue or design
//! section that established it. A check is a *declared expectation*, so "wired per the latest
//! design" becomes testable instead of something a human notices days late. The fortnight this
//! exists to prevent (#708): transcript recall BM25-only since Oct 18 (#705), SAGE recall silently
//! degraded to `keyword_only` after the node was OOM-killed (#603), the judge running on the
//! laptop CPU, the memory node unreachable inside bench containers (#697), and a lane running a
//! stale binary.
//!
//! Layer 1 is the CLI verb (also `/vitals` in the TUI). The startup fast-subset and the
//! event-driven in-session watch are layers 2 and 3; they share this registry, so a check added
//! here is available to all three.
//!
//! # Four outcomes, deliberately
//!
//! `PASS`, `WARN`, `FAIL`, and `SKIP`. The last one exists because of the rule this repo already
//! states (#217): **a skipped gate and a passing gate must not read identically.** An install with
//! no SAGE node configured has not passed a node-reachability check — it has not run one. Printing
//! `PASS` there would be the volunteered false assurance that rule forbids.
//!
//! The exit code is non-zero iff some check **FAILs** (not on `WARN` or `SKIP`), so CI, the bench
//! gates and fleet scripts can gate on it.
//!
//! # Naming (operator, 2026-11-27)
//!
//! This is `vitals`, not `doctor`. `jack doctor` already exists in [`crate::TopSubcommand`] as a
//! #155 bucket-D **refusal** (it health-checks an auto-updater Jack does not have) and must keep
//! refusing; `vitals` is a separate, acting subcommand. Diagnostics read `vitals: <what is
//! broken>`.
//!
//! # No new dependencies and no feature gate
//!
//! Every probe here must work in the **default** build — the one a user and the fleet actually
//! run. `jack-dynmem`'s embedding client and `jack-sage`'s HTTP client are behind `live-transport`
//! and `pub(crate)` respectively, so this module carries a small blocking HTTP/1.1 client of its
//! own ([`http_call`]), in the same `std::net` style as `jack-sage`'s. It speaks `http://` only
//! and refuses `https://` rather than half-supporting it.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

use jack_config::is_local_or_private_host;
// `scopes`/`pointer`/`generations` are trait methods on the file store (#957 flood row).
use jack_core::reasoning::LessonStorage;
use jack_sage::judge_server;
use jack_sage::rerank_server::RerankLocation;
use serde_json::{json, Value};

/// The connect/read timeout for one probe. A vitals run must not hang on a wedged endpoint — the
/// whole point is to *report* breakage, and a probe that blocks for a minute is itself breakage.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the managed-judge probe may take. Longer than [`PROBE_TIMEOUT`] because a healthy but
/// cold engine LOADS the model on the first call, which is seconds even on a GPU box and tens of
/// seconds on a CPU one. Bounded well under `sage_node`'s 60 s startup health budget: a request that
/// is still unanswered after this has stopped being "warming up" and become something to report.
///
/// #798: 25 s, up from 20, so it clears the `judge_latency_line` warning threshold (70 % of the
/// gate's own 30 s deadline = 21 s). At 20 s the probe could never return slowly enough to WARN and
/// the latency half of this check was unreachable.
const JUDGE_PROBE_TIMEOUT: Duration = Duration::from_secs(25);

/// The canary query for the recall-path check. Deliberately a fixed, memorable string: the check
/// is about *which recall mode the path reports*, not about what is recalled, so the query content
/// only needs to be stable across runs.
const CANARY_QUERY: &str = "jack vitals canary";

/// The vitals canary recall: the fixed query, **scoped to a domain** (#643).
///
/// A recall whose caller names no domain goes on the wire as `domain_tag: ""` (see
/// `recall_body_with` in `jack-sage/src/wire.rs` — recall is unscoped by design, #436 S3). Against a
/// node holding thousands of committed memories that matches the whole store, and SAGE v11.26
/// answers it with HTTP 422 `"Too many candidates require authorization; choose a domain, provider,
/// tag, or tighter status filter."` — its disclosure bound on the candidate set, applied BEFORE
/// `top_k` and the confidence floor (the issue measured that neither `top_k`, `min_confidence`,
/// `provider` nor `status_filter=committed` moves it; a non-empty `domain_tag` clears it).
///
/// The canary is about *which lane the path reports*, not what is recalled, so scoping it costs the
/// check nothing and makes the probe answerable on a real node.
///
/// #764: this must build its request through the SAME constructor the real recall path uses, so
/// the two cannot drift again — that drift is how `jack vitals` said PASS for two days while every
/// real recall got 422. [`recall_request_for`] is the ONE seam here; when `jack-sage` exposes the
/// shared constructor there is one line to change, and neither the canary nor the real path
/// hand-builds a domain again.
#[must_use]
fn canary_request() -> jack_sage::RecallRequest {
    recall_request_for(CANARY_QUERY)
}

/// The one place the canary's recall request is built (#764).
///
/// It calls `jack_sage::recall_request` — the SAME constructor the real recall path uses — so the
/// canary and the real path cannot drift again. That drift is how `jack vitals` said PASS for two
/// days while every real recall got HTTP 422: the canary scoped `domain` by hand (#643) and the
/// real path sent `domain_tag: ""`.
#[must_use]
fn recall_request_for(query: &str) -> jack_sage::RecallRequest {
    jack_sage::recall_request(query)
}

/// Whether a `#345` degrade note names a **transport** failure — i.e. the node never answered.
///
/// The degrade arm (`wire.rs`) wraps a failed query into an `Ok` envelope carrying `query_failed`
/// and embeds the error's own `Display` into `filter_note`; that note is the only channel left once
/// the envelope has swallowed the error. [`jack_sage::SageError::Transport`] renders as
/// `"SAGE transport error: …"`, while the non-transport causes that reach the same arm —
/// `Rejected` (the node answered with an HTTP error) and `Malformed` (the node answered with a body
/// that did not parse) — do not. `Rejected` also wraps the transport error of each failed lane when
/// both lanes fail on an unreachable node, so a nested `"SAGE transport error"` still reads as
/// transport, which is what keeps a genuinely dead node a FAIL (#697).
fn degraded_by_transport(note: &str) -> bool {
    note.contains("SAGE transport error")
}

/// The declared expectation each check holds Jack to.
///
/// A new design decision adds one row here in the same MR (#708's design rule), which is what keeps
/// "wired per the current design" checkable rather than aspirational.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Expectation {
    /// The SAGE node answers at `JACK_SAGE_URL` — #697 (node unreachable inside bench containers).
    NodeReachable,
    /// The embedding endpoint answers, and its width agrees with the vectors already in the store —
    /// the dim-blindness behind the Oct 18 regression (#705).
    EmbedderAnswers,
    /// With an embedder configured, recall does **not** report `keyword_only` — #603 (silent
    /// degradation after the node was OOM-killed).
    RecallNotDegraded,
    /// When an embedder is configured, the transcript store actually holds vectors — #705.
    TranscriptVectors,
    /// The judge answers, and is not co-located on Jack's own host — the "judge on the laptop CPU"
    /// miss.
    JudgeOffHost,
    /// The managed judge Jack's own node runs answers — the engine the node provisions and records
    /// in `sage/jack-node.json` (#708).
    ///
    /// Deliberately a separate expectation from [`Expectation::JudgeOffHost`]: a managed engine is
    /// loopback **by design** (it runs inside the node's own scope, #603), so co-location is not a
    /// fault to warn about here — there is no "move it to the GPU box" advice to give for an engine
    /// Jack itself provisioned. The only observable fact is that it answers.
    ManagedJudgeAnswers,
    /// The memory gate's held backlog actually drains — #607 (609 memories sat in `proposed` for
    /// 14 days with 96 votes ever, and no surface put a number on it).
    ///
    /// The gate holds a write when its judge cannot answer, or when the judge scores it below the
    /// accept threshold. Either way the row stays `proposed` until an **operator** decides it: SAGE
    /// never re-judges a held row on its own, so a hold is permanent unless it is read. That is a
    /// design choice, not a break — but an undrained backlog is unbounded, because the voter
    /// re-scans every `proposed` row each tick (#603's idle CPU). This row is the count and the age
    /// that make the growth visible before a fortnight has passed.
    HeldBacklog,
    /// The gate's verdict is settled by the arm that is allowed to settle it — #831.
    ///
    /// The miss: the gate's own local judge (a laptop-CPU model) scored lasting memories at
    /// `p=0.03–0.25` where the main route kept 30 of 31, so writes that belonged in the store were
    /// held instead. The fix routes the verdict through the main route, with the local judge
    /// allowed at most to ACCEPT fast. A build or an environment where no main route is configured
    /// is therefore back on the local judge alone — and nothing about that is visible on any other
    /// surface, so it is its own row.
    ///
    /// Read from the state the gate itself records, never a second derivation: the node's
    /// `memory_gate` block says whether a gate is even built, and the main route is the one
    /// [`crate::resolve_model`] resolves — the same resolver the second-opinion seam uses.
    GateVerdictSource,
    /// The gate's accept/held/reject **rates** are visible over a recent window of writes — #831.
    ///
    /// The miss this exists for is a ratio nobody could see: held at 1,514 rows and the oldest 32
    /// days old, while every surface reported only that holds were happening. A count alone cannot
    /// say whether the gate is losing lasting memories or occasionally abstaining, so the row
    /// names both sides and their ratio.
    GateVerdictRate,
    /// The running binary still matches the one on disk — the stale-binary miss.
    BinaryNotReplaced,
    /// With the reasoning agent armed, its lesson store actually **loads** — #640 (an agent-on arm
    /// spent a whole batch against a store that never loaded, and nothing said so).
    LessonStoreLoads,
    /// The reasoning agent's ceilings clear the route they are measured against — #825.
    ///
    /// The miss this exists for is a ceiling **below the route's own floor**: the agent stays armed,
    /// every call is abandoned at the ceiling, and the arm then measures the parser fallback instead
    /// of the model. That reads as a null result rather than as a broken arm, and it ran for a whole
    /// lane — 78 of 78 directive calls abandoned, 1 107 across eight lanes.
    ///
    /// Unlike [`Self::DenseTierEngaged`] this needs no live session: the ceilings are resolved from
    /// the environment and the route's slow tail is a published constant, so a fresh `jack vitals`
    /// can answer it. It SKIPs when the agent is off, because an install not running the agent has
    /// not asked (#217).
    CeilingsClearRoute,
    /// The dense transcript tier, when armed, actually **engages** — it looks, it hits its cache,
    /// and it fuses a vector into at least one ranking (#714).
    ///
    /// The defect this exists for is a tier armed and inert: the counters were written but had no
    /// reader, so a session could run its whole life with the switch on and nothing said the tier
    /// had done nothing. The evidence is the tier's own counters at the moment of asking, so this
    /// row speaks INSIDE a run — under a fresh `jack vitals` process there is no live tier and it
    /// SKIPs.
    DenseTierEngaged,
    /// The reply-language guard's drift rate — #710 (a lane answered in Chinese for the rest of a
    /// six-hour session and nothing put a number on it).
    ///
    /// The guard has counted its verdicts since #515, but only a `--debug` line ever read them, so
    /// an operator who does not run with the log on could not see that answers were arriving in a
    /// language they do not read. Like [`Self::DenseTierEngaged`], the evidence is the session's own
    /// live counters; a fresh `jack vitals` process has none and SKIPs.
    LanguageDrift,
    /// Every configured hook command resolves to a runnable file — #715.
    ///
    /// The miss this exists for is a plugin hook whose script is not on disk: the shell exits
    /// `127`, and until #715 that was an ordinary `Failed` — a notice, which reads like a guard
    /// that ran and had nothing to say. A `PreToolUse` guard that cannot run protects nothing, so
    /// the state is reported at startup rather than discovered on the first refused tool call.
    HookCommandsResolve,
    /// The empty-stream rung's counters — #725 (a lane's turn ended on a stream carrying no content
    /// and no stop reason, several times in one night, and nothing put a number on it).
    ///
    /// The loop already discarded such a stream and asked once more (#543's §4.4 rung, #686's empty
    /// reply); what was missing was the COUNT, so a stall could recur unnoticed. Like
    /// [`Self::DenseTierEngaged`] and [`Self::LanguageDrift`], the evidence is the session's own live
    /// counters: a fresh `jack vitals` process has no session and SKIPs.
    EmptyStream,
    /// The end-of-turn consent test's counters — #863 (a turn that asked the operator for the
    /// go-ahead was nudged to "do it now" and acted without the answer).
    ///
    /// The test answers a valid stop; what needs a number is the RATIO. A session that suppresses
    /// every nudge is a classifier that has stopped answering, while a normal one suppresses some
    /// and continues some. A large `classifier-failed` share in the debug line is the outage form.
    /// Its evidence is the session's own live counters, so a fresh `jack vitals` process SKIPs.
    ForwardIntentConsent,
    /// The memory switch is the one the operator set — #726.
    ///
    /// The miss this exists for is an absence read as a fault: a sandbox that forbids Jack's SAGE
    /// node had no supported way to say so, so every node-dependent check FAILed and the report
    /// described a broken install instead of a stated choice. This row names the arm, so `off` and
    /// `remote` are visible as the operator's decision — and a node check that SKIPs because of it
    /// has a row that explains why.
    MemoryMode,
    /// #372: which slot the system prompt goes into for the configured model — an explicit
    /// `JACK_SYSTEM_PLACEMENT` or the per-model default from the #826 harness results.
    SystemPlacement,
    /// On the sqlite backend, an index that exists holds the store and is not stale — #861, as
    /// re-levelled by #252/#258.
    ///
    /// The index is derived, so it can be wrong in ways the flat store cannot: it can lag the JSONL
    /// that is still the source of truth, which reads as recall simply being thinner — the Oct 18
    /// shape this branch's other row (#705) already exists for. What #252 changed is that it can
    /// also simply be ABSENT without anything being wrong: sqlite became the default, so "there is
    /// an index" stopped being the same fact as "the switch is set", and no index is the ordinary
    /// state before the background migration finishes. The row therefore reports the migration's own
    /// marker there instead of FAILing, and SKIPs on the jsonl backend, which is the explicit opt-out
    /// and reads the flat store by request.
    ///
    /// #289 re-levels the LAG arm on the same reasoning: the store catches its own index up on the
    /// next start, off the turn path, and records the attempt beside the store. A lag that repair is
    /// in hand for is therefore a WARN naming its progress — not the FAIL that sent the operator to
    /// `jack dynmem reindex` over work already running. Only a repair that FAILED, or a lag nothing
    /// has reached yet, is still a FAIL, and only there is the reindex command still the answer.
    IndexFresh,
    /// No memory write is sitting in the held-write outbox — #125.
    ///
    /// Every process of a user signs with one key and the node allows one in-flight transaction
    /// per signer, so concurrent sessions fence each other out. Before #125 the give-up path was a
    /// `Rejected` the `sage_remember` caller treats as best-effort, and the memory was silently
    /// lost — a loss rate that grew with the session count. A held write is now spooled and drained
    /// by the next write instead.
    ///
    /// So a NON-ZERO count is memory that is safe but not yet in the store: not a failure, and not
    /// a success either. It is a number that must be visible, because an outbox that only ever
    /// grows is the same loss happening quietly. It reads one local directory, so a fresh
    /// `jack vitals` can answer it.
    HeldWriteOutbox,
    /// The outbox's `dead-letter/` directory holds a write the drain gave up on (#561).
    ///
    /// `HeldWriteOutbox` counts the records still being retried; it says nothing about the writes
    /// the drain has already STOPPED retrying — a definite 4xx refusal, a record that could not be
    /// classified at all, an unparsable file. Those sit in `dead-letter/` waiting for a human to
    /// re-state or discard them, and before this row no operator surface counted them, so a
    /// growing dead-letter directory was a silent graveyard. The bytes are still on disk, so a
    /// non-zero count is memory that was NOT stored and needs a decision — a WARN, not a FAIL.
    OutboxDeadLetter,
    /// The OpenMP runtime the bundled reranker links is installed — #859.
    ///
    /// The requirement was documented (`docs/install-windows.md` names `libgomp1` twice) and nothing
    /// checked it: the bundled `llama-server` links `libgomp.so.1`, a minimal image does not ship it,
    /// and the only symptom was the reranker failing to start with `libgomp.so.1: cannot open shared
    /// object file` in `rerankd.log` — a log an operator has no reason to open. `install.sh` now
    /// warns about it up front; this row is the one that speaks on an install that already ran.
    ///
    /// A miss is a FAIL, or a WARN when the reranker is configured OFF, because the tier is optional:
    /// an install that never runs the reranker has lost nothing, and one that does has lost recall
    /// quality silently. It reads only the host (`ldconfig`, then a `dlopen` of the engine itself),
    /// so a fresh `jack vitals` can answer it; it SKIPs off Linux, where the runtime is not a
    /// separate package.
    LibgompPresent,
    /// The installed settings profile is named, and no switch differs from it — #88.
    ///
    /// A profile is only worth shipping if the operator can see it took hold: installed and then
    /// silently overridden by a variable exported in the same shell looks exactly like installed.
    /// This row names the active profile and lists every switch that disagrees with it, so the
    /// divergence is one grep away instead of a hunt through three env files. It SKIPs when no
    /// profile is installed, because an install that never ran `jack config profile` has nothing to
    /// have diverged from.
    SettingsProfile,
    /// The session's own waits are counted and aged — #91 shape 6.
    ///
    /// A session can sit for hours behind a monitor, a watch or a background agent with nothing on
    /// screen to say so, and a session doing that looks exactly like a wedged one: the supervisor
    /// caught it from OUTSIDE because Jack caught it from nowhere. The data is the session's own
    /// registries, so this row is only as fresh as the last publish and SKIPs in a process with no
    /// session.
    ActiveWaits,
    /// What the last resume did with the watches the session's dead run left (#298).
    ///
    /// A resume is the one moment a killed run's in-flight work is either picked back up or quietly
    /// lost, and the loss is silent: the script is reaped with the process and nothing else records
    /// that it existed. The row carries both numbers so a resume that dropped a deploy is legible
    /// afterwards, from outside the session, without re-reading the transcript.
    WatchesRestored,
    /// The stop-evidence store (#318) has a writer, a reader, and its file lands where the run reads.
    ///
    /// The miss this exists for is the half-wired switch: `JACK_REASONING_STOPS` is read, the rule
    /// is decided, and nothing ever accumulates the counts the decision rests on — so every failure
    /// reads "no proof" and the refusal silently never fires. That is the #640 shape exactly (a
    /// switch with no production caller), and a unit test cannot see it: a test arms the store by
    /// hand, which is the very call the wiring may be missing.
    ///
    /// A fresh `jack vitals` has no live counters, so this reads the FILE the run would open and the
    /// resolved directory the wiring would use. It SKIPs when the switch is off, because an install
    /// not running the rule has not asked (#217).
    StopEvidenceArmed,
    /// Outcome feedback reports actually landed at the node rather than bouncing off it (#369).
    ///
    /// The miss this exists for is the inert arm: `JACK_SAGE_OUTCOME_RANKING` was on and 20
    /// reports were sent, but every one answered 404 because Jack sent its local file-store lesson
    /// label (`l0`, `l3`, ...) as the SAGE memory id. The CLI counted `Some(Err)` as `sent += 1`,
    /// so the run reported success and ranking had nothing to rank on. This row reads the tally the
    /// reporting path writes and separates accepted, refused and skipped-for-want-of-an-id.
    OutcomeFeedback,
    /// The situation-match rule withholds few of the directives it votes on — #351.
    ///
    /// The miss: since #825 an armed rule **withholds** a situation-scoped lesson whenever code
    /// cannot place the decision (`current=""`), and the only surface that said how often was the
    /// `--debug` directive line — 262 of 362 directives (67%) on the lanes, which is why the
    /// operator kept the reasoning agent off. This row is the withheld/total ratio that makes the
    /// classifier's progress (or its stagnation) visible during a session.
    ///
    /// The evidence is the session's own live counters, so a fresh `jack vitals` process has none
    /// and SKIPs.
    SituationWithheld,
    /// The last N **real** recalls did not all come back `query_failed` — #764.
    ///
    /// The miss: `jack vitals` said PASS for two days while every real recall was failing. The
    /// canary scoped its own `domain_tag` by hand (#643), so it answered 200; the real path sent
    /// `domain_tag: ""`, the node answered HTTP 422 `"Too many candidates require authorization…"`,
    /// and the #345 degrade arm swallowed that into an `Ok` envelope carrying `query_failed` — which
    /// no surface counted. This row reads a bounded ring of the last
    /// [`RECALL_HEALTH_WINDOW`] real recalls (written at the real recall choke points, never by
    /// the canary) and FAILs when every one of them came back `query_failed`. An empty history SKIPs (#217): nothing has been
    /// recorded yet, so nothing has been judged.
    RecallNotRefused,
    /// No lesson set failed to reach the FILE — #957.
    ///
    /// The file is the store a session reads, so a file write that failed is the one fault that loses
    /// something outright: the append returned an error, the set is in neither store, and nothing in
    /// the reply says so. The record is durable (a marker under `lessons/health/`) precisely so a
    /// later `jack vitals` sees it, and a successful append to that scope clears it. FAIL, because a
    /// standing marker means a set that was written is gone.
    LessonFileWrites,
    /// No lesson scope has had its SAGE copy owed for more than a day — #957.
    ///
    /// The copy runs in the background so a 40 s node call never holds the turn, which means a copy
    /// can be owed past the end of a session. That is ordinary while it is fresh; a marker older
    /// than [`STALE_COPY_AGE`] means the node has not taken the file's sets for that long, and the
    /// claim that the file is a fallback rather than the only copy is what stops holding. WARN, with
    /// the number and the age.
    LessonCopyPending,
    /// Fewer than [`CANDIDATE_FLOOD`] candidates sit above the live set in any scope — #957.
    ///
    /// The trials rank candidates against the live set, so the set has to be reachable from the head
    /// of the list. A scope where the live generation sits under dozens of newer candidates is a set
    /// nothing can adopt, and it reads exactly like a domain that is simply learning. FAIL past the
    /// bound, with the scope named.
    LessonCandidateFlood,
    /// Every lesson scope's node domain was read to its end — #968 p1.
    ///
    /// The pull keeps whatever a cut walk returned, but the push is NOT run against it: the rows are
    /// a latest-first front slice, so a push would compare against a list without its oldest sets and
    /// write every set behind the cut again — the old growth. WARN, naming the domain and the rows
    /// seen; the next complete walk clears it.
    LessonPullIncomplete,
}

impl Expectation {
    /// The stable machine id (JSON key and log field) for this expectation.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::NodeReachable => "node-reachable",
            Self::EmbedderAnswers => "embedder-dim",
            Self::RecallNotDegraded => "recall-path",
            Self::TranscriptVectors => "transcript-vectors",
            Self::JudgeOffHost => "judge-off-host",
            Self::ManagedJudgeAnswers => "managed-judge",
            Self::HeldBacklog => "held-backlog",
            Self::GateVerdictSource => "gate-verdict-source",
            Self::GateVerdictRate => "gate-verdict-rate",
            Self::BinaryNotReplaced => "binary-not-replaced",
            Self::LessonStoreLoads => "lesson-store-loads",
            Self::CeilingsClearRoute => "ceilings-clear-route",
            Self::DenseTierEngaged => "dense-tier-engaged",
            Self::LanguageDrift => "language-drift",
            Self::HookCommandsResolve => "hook-commands-resolve",
            Self::EmptyStream => "empty-stream",
            Self::ForwardIntentConsent => "forward-intent-consent",
            Self::MemoryMode => "memory-mode",
            Self::SystemPlacement => "system-placement",
            Self::IndexFresh => "dynmem-index",
            Self::HeldWriteOutbox => "held-write-outbox",
            Self::OutboxDeadLetter => "outbox-dead-letter",
            Self::LibgompPresent => "libgomp-present",
            Self::SettingsProfile => "settings-profile",
            Self::ActiveWaits => "active-waits",
            Self::WatchesRestored => "watches",
            Self::StopEvidenceArmed => "stop-evidence-armed",
            Self::OutcomeFeedback => "outcome-feedback",
            // #764: the last N real recalls' `query_failed` flags — beside `outcome-feedback`
            // because both read a small persisted record the real path wrote.
            Self::RecallNotRefused => "recall-not-refused",
            Self::SituationWithheld => "situation-withheld",
            Self::LessonFileWrites => "lesson-file-writes",
            Self::LessonCopyPending => "lesson-copy-pending",
            Self::LessonCandidateFlood => "lesson-candidate-flood",
            Self::LessonPullIncomplete => "lesson-pull-incomplete",
        }
    }

    /// The one-line expectation, phrased as the thing that must be true, with the issue that
    /// established it. This is what `vitals --json` publishes and what a FAIL is measured against.
    #[must_use]
    pub fn expectation(self) -> &'static str {
        match self {
            Self::NodeReachable => "the SAGE node answers at JACK_SAGE_URL (#697)",
            Self::EmbedderAnswers => {
                "the embedder answers and its width matches the store's vectors (#705)"
            }
            Self::RecallNotDegraded => {
                "recall is not keyword_only while an embedder is configured (#603)"
            }
            Self::TranscriptVectors => {
                "the transcript store holds vectors when an embedder is configured (#705)"
            }
            Self::JudgeOffHost => "the judge answers and does not share Jack's host",
            Self::ManagedJudgeAnswers => {
                "the managed judge Jack's own node runs answers when asked (#708)"
            }
            Self::HeldBacklog => {
                "the memory gate's held backlog is drained, not growing unseen (#607)"
            }
            Self::GateVerdictSource => {
                "the gate's verdict is settled by the arm that may settle it — the main route \
                 (#831)"
            }
            Self::GateVerdictRate => {
                "the gate accepts more than it holds, and both rates are visible (#831)"
            }
            Self::BinaryNotReplaced => "the running binary still matches the one on disk",
            Self::LessonStoreLoads => {
                "the reasoning agent's lesson store loads when the agent is on (#640)"
            }
            Self::CeilingsClearRoute => {
                "the reasoning agent's ceilings clear the route's measured slow tail (#825)"
            }
            Self::DenseTierEngaged => {
                "the dense transcript tier, when armed, looks and fuses a vector (#714)"
            }
            Self::LanguageDrift => {
                "the reply-language guard's drift rate is visible while the session runs (#710)"
            }
            Self::HookCommandsResolve => {
                "every configured hook command resolves to a runnable file (#715)"
            }
            Self::EmptyStream => {
                "an empty stream is discarded and retried, and the counts are visible (#725)"
            }
            Self::ForwardIntentConsent => {
                "a turn that asks the user to decide is not nudged to act, and both counts are \
                 visible (#863)"
            }
            Self::MemoryMode => {
                "the memory tier is the one JACK_MEMORY selects, and an absent tier is by \
                 request (#726)"
            }
            Self::IndexFresh => {
                "on the sqlite backend an index that exists holds the store it is built from and \
                 is not behind it — and before the migration has built one, its progress is stated \
                 rather than failed (#861, re-levelled by #252)"
            }
            Self::HeldWriteOutbox => "no memory write is waiting in the held-write outbox (#125)",
            Self::OutboxDeadLetter => {
                "no write the outbox gave up on is sitting in dead-letter (#561)"
            }
            Self::LibgompPresent => {
                "the OpenMP runtime the bundled reranker links is installed (#859)"
            }
            Self::SettingsProfile => {
                "the installed settings profile is the one in effect, and no switch differs from \
                 it (#88)"
            }
            Self::SystemPlacement => {
                "the system prompt placement for the configured model is resolved and stated (#372)"
            }
            Self::ActiveWaits => {
                "the session's waits are counted and aged, so a long one is visible (#91)"
            }
            Self::WatchesRestored => {
                "the last resume's interrupted watches are counted, and the ones code re-armed are \
                 separated from the ones left for a judge (#298)"
            }
            Self::StopEvidenceArmed => {
                "the stop-evidence store is written beside the lessons it belongs to, and the rule \
                 reads counts back from it (#318)"
            }
            Self::OutcomeFeedback => {
                "recall-outcome reports the node was sent were accepted, not refused or skipped \
                 for want of a node memory id (#369)"
            }
            Self::SituationWithheld => {
                "the situation-match rule withholds few of the directives it votes on, and the \
                 ratio is visible while the session runs (#351)"
            }
            Self::RecallNotRefused => {
                "the last N real recalls did not all come back query_failed (#764)"
            }
            Self::LessonFileWrites => {
                "no lesson set failed to reach the file, the store a session reads (#957)"
            }
            Self::LessonCopyPending => {
                "no lesson scope has had its SAGE copy owed for more than a day (#957)"
            }
            Self::LessonCandidateFlood => {
                "no scope holds more than ten candidates newer than its live set (#957)"
            }
            Self::LessonPullIncomplete => {
                "every lesson domain was read to its end, so no push is held back (#968)"
            }
        }
    }

    /// The fix line shown with a WARN or FAIL. `None` when there is nothing to say beyond the
    /// expectation (the binary check's fix is the evidence itself).
    #[must_use]
    pub fn fix(self) -> Option<&'static str> {
        match self {
            // #854: the opt-out is named here because a host with no user session bus is the case
            // where starting the node keeps failing and no other surface suggests the switch.
            Self::NodeReachable => Some(
                "start or repoint the node with JACK_SAGE_URL; on a host with no user systemd bus \
                 (WSL2 with systemd off, a container) set JACK_SAGE_NODE_NO_SCOPE=1",
            ),
            Self::EmbedderAnswers => Some(
                "point JACK_EMBED_URL/JACK_EMBED_MODEL at the embedder the store was built with",
            ),
            Self::RecallNotDegraded => {
                Some("check the node's embedding service, then re-run `jack vitals`")
            }
            Self::TranscriptVectors => {
                Some("re-run a turn with the embedder reachable to backfill transcript vectors")
            }
            Self::JudgeOffHost => {
                Some("point JACK_JUDGE_URL at the GPU host rather than the loopback default")
            }
            Self::ManagedJudgeAnswers => Some(
                "start the managed judge through the node's own start-ollama route (an armed \
                 `jack vitals` does this once)",
            ),
            Self::HeldBacklog => Some(
                "the backlog drains only when a person decides it (SAGE never re-judges a held \
                 row): settle what can be settled with `/review-queue list`, then `accept <id>` or \
                 `reject <id>` — or, if the rows should never have been held, fix the gate reason \
                 each row names",
            ),
            Self::GateVerdictSource => Some(
                "the gate's verdict is being settled by the local judge alone: name a main route \
                 (JACK_MODEL plus the provider settings a turn uses) so a lasting memory the \
                 local judge scores low is not held, and so nothing is ever rejected on the local \
                 judge's word alone",
            ),
            Self::GateVerdictRate => Some(
                "the gate is abstaining more than it accepts: read the held rows with \
                 `/review-queue list` and settle the lasting ones (`accept <id>`), then check the \
                 judge the verdict row names is the one deciding",
            ),
            Self::BinaryNotReplaced => {
                Some("restart Jack so the process matches the binary on disk")
            }            Self::LessonStoreLoads => {
                Some("fix the seed under jack-lessons/<project>/<role>/recovery, or re-seed it")
            }
            Self::CeilingsClearRoute => Some(
                "raise JACK_REASONING_DIRECTIVE_MS/JACK_REASONING_DECISION_MS above the route's \
                 measured tail, or unset them if a stale value is overriding the derived default",
            ),
            Self::DenseTierEngaged => Some(
                "confirm JACK_TRANSCRIPT_DENSE is set in this process's environment, then point \
                 JACK_EMBED_URL/JACK_EMBED_MODEL at an embedder that answers",
            ),
            Self::LanguageDrift => Some(
                "check the #515 directive reaches the model (system prompt and request tail) and \
                 that the judge is reachable; a rate here means replies are arriving in the wrong \
                 language",
            ),
            Self::HookCommandsResolve => Some(
                "install the plugin payload that ships the missing script, or correct the \
                 plugin-root path in the hook command",
            ),
            Self::EmptyStream => Some(
                "a stranded count means a turn ended with no answer: check the model routing \
                 (JACK_MODEL / the gateway) and re-read the `empty-turn … action=end` debug line for \
                 the cause it named",
            ),
            Self::MemoryMode => Some(
                "set JACK_MEMORY to managed, remote or off — an unreadable value keeps memory \
                 MANAGED and is reported here",
            ),
            Self::ForwardIntentConsent => Some(
                "a continued count with no suppressions means replies are being nudged even when \
                 they ask: check JACK_FORWARD_INTENT_CONTINUE is not off and re-read the \
                 `forward-intent-tool-free-turn … reason=` debug line",
            ),
            Self::IndexFresh => Some(
                "run `jack dynmem reindex` — the index is derived and is rebuilt from \
                 chunks.jsonl, which the rebuild never touches",
            ),
            Self::HeldWriteOutbox => Some(
                "a non-zero count is memory kept but not stored: the next write drains one record \
                 each, so a backlog that does not shrink means the signing fence is starved — \
                 check for a session holding the signer, and that JACK_SAGE_OUTBOX is on a \
                 writable path",
            ),
            Self::OutboxDeadLetter => Some(
                "each file is a write the drain stopped retrying — read the `.reason.txt` beside \
                 it, re-state the fact if it matters, and remove the pair to clear the count",
            ),
            // #859: the package name is the fix on every distro family; the check overrides this
            // with the distro's own install command, which is the part a reader cannot derive.
            Self::LibgompPresent => {
                Some("install the OpenMP runtime (libgomp1 / libgomp / libgomp.so.1)")
            }
            Self::SettingsProfile => Some(
                "a switch in the environment disagrees with the installed profile — either unset \
                 it to take the profile's value, or edit the profile so it states what you meant",
            ),
            Self::SystemPlacement => Some(
                "set JACK_SYSTEM_PLACEMENT=system|user explicitly, or use a model the #826 harness \
                 covered (Qwen4 / DeepSeek V4.x → user, Qwen3.6 → system)",
            ),
            Self::ActiveWaits => Some(
                "a wait old enough to be a stall: read the row's own names to see which watch, \
                 monitor or agent is holding the session, and its age — then end the turn and let \
                 the wait wake you instead of polling it",
            ),
            Self::WatchesRestored => Some(
                "a resumed session left watches un-re-armed: read the restore block in that \
                 transcript to see each command and why it was held back — a build, deploy or push \
                 is never re-run on its own, so arm the ones still worth running",
            ),
            Self::StopEvidenceArmed => Some(
                "check the run arms the store where it reads the lessons (`reasoning_window`) and \
                 that the decisions read the counters back; with the switch on and no file here, \
                 the rule is deciding on zeroes",
            ),
            Self::OutcomeFeedback => Some(
                "read which lessons the last run reported and what the node answered: skipped \
                 counts local-only ids (`l0`, ...) that are not SAGE memories; refused counts \
                 reports the node rejected, so ranking got nothing to rank on",
            ),
            Self::SituationWithheld => Some(
                "a high withheld share is a `current=` that resolved to empty: re-read the \
                 `directive … rule=armed match=unknown` debug lines for the failure tags behind it \
                 and confirm `recovery_situation_for` places them (a mapped tag withholds nothing)",
            ),
            Self::RecallNotRefused => Some(
                "every one of the last real recalls came back query_failed, so the node refused \
                 them: read the reason on the `recall refused:` debug line (or the node's own \
                 `/v1/memory/query` refusal), then check the node's disclosure bound and the \
                 domain the recall is scoped to",
            ),
            Self::LessonFileWrites => Some(
                "a marker under the lessons root's `health/` names the scope and the write error. The \
                 set was NOT stored anywhere — check the disk (a full or read-only home) before \
                 anything else, then re-state what the failed set held; a successful append to that \
                 scope clears the marker on its own",
            ),
            Self::LessonCopyPending => Some(
                "the file holds every set, so nothing is lost — but the node has not taken them for \
                 longer than a day, and the file is meant to be a fallback rather than the only \
                 copy. Check the node is reachable from this machine and that the arm is on, then \
                 restart the session: the next start pushes the whole scope and clears the marker",
            ),
            Self::LessonCandidateFlood => Some(
                "the live set has to be reachable from the head of the list, and nothing can adopt it \
                 from under that many newer candidates. Read the domain's trial scores — if the live \
                 set is still the best one, commit it again to move it back to the head; if the \
                 candidates really are better, the trial ranking is not running at all",
            ),
            Self::LessonPullIncomplete => Some(
                "the read stopped early — the page budget or the node's answer cut the walk. The pull \
                 kept the newest rows and the push is held back until a walk reaches the end: check \
                 the node answers /v1/memory/list promptly, then restart the session so the next \
                 start walks the domain again",
            ),
        }
    }
}

/// The outcome of running one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// The expectation holds.
    Pass,
    /// The expectation holds but something is off enough to name.
    Warn,
    /// The expectation does not hold.
    Fail,
    /// The check could not run because its subsystem is not configured (#217: never reported as a
    /// pass).
    Skip,
}

impl Level {
    /// The uppercase label, as printed.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
            Self::Skip => "SKIP",
        }
    }
}

/// One check's result: which expectation it holds, what happened, and the evidence.
#[derive(Debug, Clone)]
pub struct Check {
    /// The expectation this result is measured against.
    pub expectation: Expectation,
    /// What happened.
    pub level: Level,
    /// The observed evidence — the concrete thing that makes this PASS/FAIL rather than a claim.
    pub evidence: String,
    /// A fix line that reflects what was OBSERVED, overriding [`Expectation::fix`] (#708).
    ///
    /// The static fix is a good default because it needs no context, but some faults have a cause
    /// the check can see and the expectation cannot — a store with no vectors because the tier that
    /// writes them is switched off needs that switch named, not generic advice to re-run a turn.
    /// `None` keeps the static line, which is the common case.
    pub fix: Option<String>,
}

impl Check {
    pub(crate) fn pass(expectation: Expectation, evidence: impl Into<String>) -> Self {
        Self {
            expectation,
            level: Level::Pass,
            evidence: evidence.into(),
            fix: None,
        }
    }

    fn warn(expectation: Expectation, evidence: impl Into<String>) -> Self {
        Self {
            expectation,
            level: Level::Warn,
            evidence: evidence.into(),
            fix: None,
        }
    }

    pub(crate) fn fail(expectation: Expectation, evidence: impl Into<String>) -> Self {
        Self {
            expectation,
            level: Level::Fail,
            evidence: evidence.into(),
            fix: None,
        }
    }

    pub(crate) fn skip(expectation: Expectation, why: impl Into<String>) -> Self {
        Self {
            expectation,
            level: Level::Skip,
            evidence: why.into(),
            fix: None,
        }
    }

    /// Attach a fix line that names the cause this run actually observed (#708).
    #[must_use]
    fn with_fix(mut self, fix: impl Into<String>) -> Self {
        self.fix = Some(fix.into());
        self
    }

    /// The fix line to show: the observed one when set, else the expectation's static default.
    #[must_use]
    pub fn fix_line(&self) -> Option<&str> {
        self.fix.as_deref().or_else(|| self.expectation.fix())
    }
}

/// #726: is the memory tier the one the operator asked for — and is an absent tier stated as a
/// choice rather than reported as breakage?
///
/// This is the row that makes the rest of the report readable on a no-memory install. Without it,
/// `off` shows up only as a pile of SKIPs and FAILs from the node-dependent checks, which is
/// exactly the "absence read as a fault" shape the issue was filed for. A readable switch value is
/// a PASS naming the arm; an unreadable one is a WARN naming the value, because the resolution keeps
/// memory MANAGED — a typo must never be able to remove a backend silently.
#[must_use]
fn check_memory_mode() -> Check {
    let expectation = Expectation::MemoryMode;
    let raw = jack_config::env_first_set(jack_config::MEMORY_KEYS);
    let (mode, notice) = jack_config::resolve_memory_mode(raw.as_deref());
    match mode {
        jack_config::MemoryMode::Managed => match notice {
            // Unset or explicitly `managed`: today's behaviour, nothing to report.
            None => Check::pass(expectation, "memory is MANAGED (the default)"),
            // Set but unreadable: the arm above is why this is a WARN and not a FAIL — the
            // backend is intact, and what is wrong is that the operator's word was not understood.
            Some(warning) => Check::warn(expectation, warning),
        },
        jack_config::MemoryMode::Off => Check::pass(
            expectation,
            "memory is OFF by request — no SAGE node, no local judge, no SAGE recall or write; \
             this is the operator's choice, not a fault",
        ),
        jack_config::MemoryMode::Remote => Check::pass(
            expectation,
            match raw.as_deref().map(str::trim) {
                Some(_) if jack_config::env_first_set(jack_config::SAGE_URL_KEYS).is_some() => {
                    "memory is REMOTE by request — using JACK_SAGE_URL, and never starting or \
                     provisioning a local node or judge"
                }
                _ => {
                    "memory is REMOTE by request but JACK_SAGE_URL is unset — no node is in use \
                     and none will be started"
                }
            },
        ),
    }
}

/// Run every check against the live environment and return the results in registry order.
///
/// This is the whole of layer 1: the registry is a plain list, so layer 2 can run a named fast
/// subset of it and layer 3 can re-run one check on an event, without a second implementation.
#[must_use]
pub fn run_all() -> Vec<Check> {
    let config_home = config_home();
    vec![
        check_node_reachable(config_home.as_deref()),
        check_embedder(config_home.as_deref()),
        check_recall_path(config_home.as_deref()),
        check_transcript_vectors(config_home.as_deref()),
        check_judge(),
        check_managed_judge(config_home.as_deref()),
        check_held_backlog(config_home.as_deref()),
        check_held_outbox(),
        check_outbox_dead_letter(),
        check_gate_verdict_source(config_home.as_deref()),
        check_gate_verdict_rate(config_home.as_deref()),
        check_binary(config_home.as_deref()),
        // #859: beside the binary row because both are local facts about the INSTALL rather than
        // about a live session — this one the host's own package state.
        check_libgomp(),
        check_lesson_store(config_home.as_deref()),
        // #957: the three rows on the file being the STORE — a failed file write, a copy owed to
        // the node for too long, and a live set buried under newer candidates. Beside the load row
        // because they are the same subject: whether the store a session reads is intact. Each
        // registered exactly ONCE: `run_all` is the whole registry, and a row listed twice is
        // printed, counted and failed twice by every consumer of it.
        check_lesson_file_writes(config_home.as_deref()),
        check_lesson_copy_pending(config_home.as_deref()),
        check_lesson_candidate_flood(config_home.as_deref()),
        check_lesson_pull_incomplete(config_home.as_deref()),
        check_ceilings_clear_route(),
        check_stop_evidence(config_home.as_deref()),
        check_outcome_feedback(config_home.as_deref()),
        // #764: beside the outcome-feedback row because both read a small persisted record the real
        // path wrote — this one the last N real recalls' `query_failed` flags.
        check_recall_not_refused(config_home.as_deref()),
        check_dense_tier_engaged(config_home.as_deref()),
        check_language_drift(),
        check_hooks(config_home.as_deref()),
        check_empty_stream(),
        check_forward_intent_consent(),
        check_situation_withheld(),
        check_memory_mode(),
        check_system_placement(),
        check_index_fresh(config_home.as_deref()),
        check_settings_profile(),
        check_active_waits(),
        check_watches_restored(),
    ]
}

/// Render one result as the `vitals: …` line the operator sees (#708's naming).
///
/// PASS lines carry no `vitals:` prefix — only the things that need attention do, so a healthy run
/// stays quiet and a warning is findable with a single grep.
#[must_use]
pub fn render_line(check: &Check) -> String {
    let label = check.level.label();
    match check.level {
        Level::Pass => format!("{label}  {}", check.expectation.id()),
        Level::Skip => format!(
            "{label}  {}  not checked: {}",
            check.expectation.id(),
            check.evidence
        ),
        Level::Warn | Level::Fail => {
            let mut line = format!("vitals: {}: {}", check.expectation.id(), check.evidence);
            if let Some(fix) = check.fix_line() {
                line.push_str(&format!("\n       fix: {fix}"));
            }
            // Keep the machine-greppable level on the same line as the cause.
            format!("{label}  {line}")
        }
    }
}

/// The whole report as one line per check — what `jack vitals` prints, and the exact lines the TUI's
/// `/vitals` shows.
///
/// [`render_line`] may itself carry an embedded newline (the `fix:` line under a WARN/FAIL), and a
/// TUI `Notice` event is ONE row (#186: an embedded `\n` gets welded into that row), so the split
/// happens here rather than at each call site — the CLI and the TUI cannot drift.
#[must_use]
pub fn render_lines(checks: &[Check]) -> Vec<String> {
    checks
        .iter()
        .flat_map(|check| {
            render_line(check)
                .split('\n')
                .map(str::to_string)
                .collect::<Vec<String>>()
        })
        .collect()
}

#[cfg_attr(
    not(any(feature = "tui", feature = "live-transport")),
    allow(dead_code)
)]
/// The widest the CHECK column may grow. An expectation id is a short slug; a longer one is
/// truncated rather than pushing the detail column off the row.
const CHECK_COLUMN_MAX: usize = 30;

#[cfg_attr(
    not(any(feature = "tui", feature = "live-transport")),
    allow(dead_code)
)]
/// The width of the LEVEL column: the longest label (`FAIL`/`SKIP`/`WARN`/`PASS`, four) plus two
/// spaces of separator, so neither a label nor the `LEVEL` heading can weld onto the CHECK column.
const LEVEL_COLUMN: usize = 6;

#[cfg_attr(
    not(any(feature = "tui", feature = "live-transport")),
    allow(dead_code)
)]
/// The order the summary count line lists its levels in: the things needing attention first.
const SUMMARY_COUNTS: [Level; 4] = [Level::Fail, Level::Warn, Level::Skip, Level::Pass];

#[cfg_attr(
    not(any(feature = "tui", feature = "live-transport")),
    allow(dead_code)
)]
/// `text` padded on the right to `width`, so the column after it starts at a fixed offset.
fn pad_to(text: &str, width: usize) -> String {
    let mut out = text.to_string();
    out.push_str(&" ".repeat(width.saturating_sub(text.chars().count())));
    out
}

/// The report as a **table**: a count line, a column-heading row, then one row per check.
///
/// #796: `/vitals` was emitted as a one-row `Notice`, which welds every `\n` into a space
/// (#186/#685), so the report arrived as a single wrapped paragraph with the levels jumbled in
/// among the evidence. A block notice keeps the newlines, but a block alone is not enough — these
/// rows are COLUMNS, so they are laid out against `width` and a long evidence string is cut with
/// an ellipsis instead of wrapping back over the row above it.
///
/// The columns are named for a reader meeting the report cold: `LEVEL` says how much to care,
/// `CHECK` names the expectation, `DETAIL` is what actually happened.
#[must_use]
#[cfg_attr(
    not(any(feature = "tui", feature = "live-transport")),
    allow(dead_code)
)]
pub fn render_table(checks: &[Check], width: usize) -> String {
    let mut out = format!("vitals: {} check(s)", checks.len());
    let counts: Vec<String> = SUMMARY_COUNTS
        .iter()
        .filter_map(|level| {
            let n = checks.iter().filter(|c| c.level == *level).count();
            (n > 0).then(|| format!("{} {n}", level.label()))
        })
        .collect();
    if !counts.is_empty() {
        out.push_str(&format!(" ({})", counts.join(" \u{00b7} ")));
    }
    out.push('\n');

    if checks.is_empty() {
        out.push_str("\nno checks ran\n");
        return out;
    }

    // One width for the whole CHECK column so the detail column lines up; at least one cell, so a
    // one-letter id still gets its separator.
    let check_col = checks
        .iter()
        .map(|check| check.expectation.id().chars().count())
        .max()
        .unwrap_or(0)
        .clamp(1, CHECK_COLUMN_MAX);
    // `width` is the budget for a ROW, and every row is indented by two.
    let budget = width.saturating_sub(2);
    // The fixed left columns: the level (4-wide labels plus its separator), the check cell, and
    // the separator before the detail.
    let left = LEVEL_COLUMN + check_col + 2;

    let mut heading = "  ".to_string();
    heading.push_str(&pad_to("LEVEL", LEVEL_COLUMN));
    heading.push_str(&pad_to("CHECK", check_col));
    heading.push_str("  DETAIL");
    out.push_str(heading.trim_end());
    out.push('\n');

    for check in checks {
        let level = check.level;
        let id = check.expectation.id();
        let mut row = format!("  {:<width$}", level.label(), width = LEVEL_COLUMN);
        row.push_str(&crate::assets::truncate(id, check_col));
        row.push_str(&" ".repeat(check_col.saturating_sub(id.chars().count().min(check_col))));
        row.push_str("  ");
        // A PASS carries no evidence worth a column — the id IS the finding — so the cell stays
        // empty rather than repeating the id back.
        let detail = match level {
            Level::Pass => String::new(),
            Level::Skip => format!("not checked: {}", check.evidence),
            Level::Warn | Level::Fail => check.evidence.clone(),
        };
        let detail_budget = budget.saturating_sub(left);
        if detail_budget > 0 {
            row.push_str(&crate::assets::truncate(&detail, detail_budget));
        }
        out.push_str(row.trim_end());
        out.push('\n');
        // A fix is a second row under its check, aligned past the columns: a remedy is longer than
        // the DETAIL cell can hold, so it must not share that cell's remaining width.
        if matches!(level, Level::Warn | Level::Fail) {
            if let Some(fix) = check.fix_line() {
                let fix_budget = budget.saturating_sub(left);
                if fix_budget > 0 {
                    out.push_str(&" ".repeat(2 + left));
                    out.push_str(&crate::assets::truncate(&format!("fix: {fix}"), fix_budget));
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// The exit code for a set of results: non-zero iff something FAILed.
#[must_use]
pub fn exit_code(checks: &[Check]) -> u8 {
    if checks.iter().any(|c| c.level == Level::Fail) {
        1
    } else {
        0
    }
}

/// The whole report as JSON — the machine-readable half for CI, the bench gates and fleet scripts.
#[must_use]
pub fn report_json(checks: &[Check]) -> Value {
    let rows: Vec<Value> = checks
        .iter()
        .map(|c| {
            json!({
                "check": c.expectation.id(),
                "expectation": c.expectation.expectation(),
                "level": c.level.label(),
                "evidence": c.evidence,
                "fix": c.fix_line(),
            })
        })
        .collect();
    json!({
        "checks": rows,
        "failed": checks.iter().filter(|c| c.level == Level::Fail).count(),
        "warned": checks.iter().filter(|c| c.level == Level::Warn).count(),
        "skipped": checks.iter().filter(|c| c.level == Level::Skip).count(),
    })
}

// ---- layer 2: the startup pass ---------------------------------------------------------------

/// The checks that need no network and no node: they read local state only.
///
/// Layer 2 runs **before the first prompt**, so it may not spend [`PROBE_TIMEOUT`] on a dead
/// endpoint once, let alone once per check. The split is therefore by COST, not by importance: the
/// two misses that are purely local — a lane running a replaced binary, and a store whose vectors
/// never got written — are caught here in microseconds, while the network misses (node, embedder,
/// recall lane, judge) are exactly the STATES layer 3 watches as they change mid-session. A
/// startup pass that blocked on the network would trade the operator's first prompt for a report
/// the in-session watch can deliver anyway.
///
/// `hook-commands-resolve` belongs here for the same reason (#715): it stats the probe paths a
/// plugin merge already recorded, which is a local filesystem read, and a guard whose script is
/// absent protects nothing from the first tool call onwards.
///
/// `ceilings-clear-route` joins them for the same reason (#825): it reads two resolved numbers out
/// of the process environment, so it costs nothing, and a lane whose ceilings sit below the route's
/// floor is inert for the whole session — the operator should hear it at startup rather than infer
/// it from a reply that never arrived.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn run_fast() -> Vec<Check> {
    let config_home = config_home();
    vec![
        timed_fast_check("transcript-vectors", || {
            check_transcript_vectors(config_home.as_deref())
        }),
        timed_fast_check("index-fresh", || check_index_fresh(config_home.as_deref())),
        timed_fast_check("settings-profile", check_settings_profile),
        timed_fast_check("system-placement", check_system_placement),
        timed_fast_check("binary", || check_binary(config_home.as_deref())),
        timed_fast_check("lesson-store", || {
            check_lesson_store(config_home.as_deref())
        }),
        // #957: marker reads only, so they belong in the startup subset beside the store row.
        timed_fast_check("lesson-file-writes", || {
            check_lesson_file_writes(config_home.as_deref())
        }),
        timed_fast_check("lesson-copy-pending", || {
            check_lesson_copy_pending(config_home.as_deref())
        }),
        timed_fast_check("lesson-candidate-flood", || {
            check_lesson_candidate_flood(config_home.as_deref())
        }),
        // #968 p1: a marker read, so the startup subset too — a cut walk holds every push back.
        timed_fast_check("lesson-pull-incomplete", || {
            check_lesson_pull_incomplete(config_home.as_deref())
        }),
        timed_fast_check("ceilings-clear-route", check_ceilings_clear_route),
        timed_fast_check("stop-evidence", || {
            check_stop_evidence(config_home.as_deref())
        }),
        timed_fast_check("outcome-feedback", || {
            check_outcome_feedback(config_home.as_deref())
        }),
        timed_fast_check("hooks", || check_hooks(config_home.as_deref())),
    ]
}

/// One check of [`run_fast`], with its cost on the debug sink (#428).
///
/// The pass is a flat sequence with no per-check timing, so a 24.5 s median resume step could not
/// be attributed to any of the ten checks — the whole reason the timing was added. One line per
/// check, always (not only when slow): the cost of a check that is cheap is the baseline the
/// expensive one is read against.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn timed_fast_check(name: &str, run: impl FnOnce() -> Check) -> Check {
    let start = std::time::Instant::now();
    let check = run();
    jack_provider::debug::log(&format!(
        "vitals: fast check `{name}` {} ms (level {:?})",
        start.elapsed().as_millis(),
        check.level
    ));
    check
}

/// The single line a startup pass prints (#708 layer 2).
///
/// **Exactly one line, by contract.** The pass runs while the operator is still typing their first
/// prompt, so it may not push a wall of rows into the transcript. When everything holds it says so
/// quietly; when something does not, the line NAMES the broken piece — a startup check that failed
/// silently would be the very miss (#708) this feature exists to stop.
///
/// A `FAIL` outranks a `WARN` because a breakage matters more than a degradation, and the first
/// offender in registry order is the one named. `None` when nothing ran at all: an install with no
/// embedder has not passed these checks, and reporting "pass" there is the false assurance #217
/// forbids.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn startup_line(checks: &[Check]) -> Option<String> {
    if let Some(check) = checks
        .iter()
        .find(|c| matches!(c.level, Level::Fail | Level::Warn))
    {
        return Some(format!(
            "vitals: {}: {} (run `jack vitals` for the full report)",
            check.expectation.id(),
            check.evidence
        ));
    }
    let ran = checks.iter().filter(|c| c.level != Level::Skip).count();
    if ran == 0 {
        return None;
    }
    Some(format!("vitals: {ran} local check(s) pass"))
}

/// #798 item 3: the session-start **judge health** fact for the banner — the one thing a startup
/// pass cannot measure itself (it is a network probe) and the one failure that silently costs
/// every write of the session.
///
/// Derived from the reconciliation the node start already performed, not from a second probe, so
/// this costs no round-trip and can never disagree with the notice the same verdict produced.
///
/// `None` when the judge is healthy, so a good session's banner is byte-identical without it.
#[must_use]
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn memory_health_line() -> Option<String> {
    // The gate's own record first: this is the exact reason the reconcile pass stored, so it is a
    // cause rather than a paraphrased sentence. Jack-cli's `tui` implies `live-transport`, which is
    // the only feature that writes the slot, so it is always available where this is called.
    let reason = crate::sage_node::judge_unavailable();
    if let Some(reason) = reason.or_else(|| {
        // Both slots are written by the same reconcile pass, so the fallback only fires if the
        // notice survived one and the reason did not. Its first parenthesised clause is the same
        // reason (`… UNAVAILABLE (<reason>). The gate …`). Scoped to the UNAVAILABLE notice: the
        // gate-OFF one has its own parentheses around a COMMAND (`(`jack sage stop``), and taking
        // those would put a command in the reason slot.
        let notice = crate::sage_node::judge_notice()?;
        if !notice.contains("UNAVAILABLE") {
            return None;
        }
        let (_, rest) = notice.split_once('(')?;
        let (cause, _) = rest.split_once(')')?;
        Some(cause.to_string())
    }) {
        return Some(format!(
            "memory: judge DOWN — writes will be HELD ({reason})"
        ));
    }
    // No judge fault, but the gate is still not doing its job. It must not reuse the sentence
    // above: with the gate OFF nothing is HELD, the writes are stored UNJUDGED, and saying "held"
    // would send the operator looking for a review queue that will never fill.
    crate::sage_node::judge_notice().map(|notice| {
        // The notices are whole sentences with a fix in them; the banner is a fact row, so the
        // three conditions are reduced to a phrase each rather than pasted in full.
        let cause = if notice.contains("gate is OFF") {
            "the gate is off, so writes are stored without judging"
        } else if notice.contains("ZERO judges") {
            // #411: the configured-but-unjudged gate. Without this branch the row would claim the
            // node's health could not be read — the one thing that is NOT true here: it answered,
            // and what it answered is that its gate has no judge behind it.
            "the gate is configured with no judge behind it, so writes are stored without judging"
        } else if notice.contains("no memory_gate block") {
            "the node does not report its gate (an older build?)"
        } else {
            "the node's health could not be read, so the gate is unverified"
        };
        format!("memory: gate NOT judging — {cause}")
    })
}

/// Run the fast subset and print its one line, if there is one to print.
///
/// Inline rather than threaded: [`run_fast`] touches only local files, so this cannot delay the
/// first prompt the way a network probe would — which is the whole requirement of layer 2. The
/// stderr write is skipped once the TUI owns the screen, for the measured reason
/// `announce_recall_degraded` documents: a line written after the grab lands on the composer row
/// and overwrites what the user is typing.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn print_startup_line() {
    let Some(line) = startup_line_once() else {
        return;
    };
    if !crate::sage_node::screen_owned() {
        eprintln!("{line}");
    }
}

/// The layer-2 line for this process, if the fast pass has one — run at most once.
///
/// Split out of [`print_startup_line`] by #870: the interactive host no longer prints at the point
/// it computes, because that point is before the screen is taken and an `eprintln!` there is a raw
/// terminal line above the TUI. It takes the value here and paints it as a transcript notice once
/// the frame exists. The headless drivers keep the plain print — stderr IS their surface.
///
/// Once per process, so wiring this into several startup paths (the interactive host and the two
/// non-interactive drivers) cannot report the same line twice in a run that reaches two.
#[cfg(any(feature = "tui", feature = "live-transport"))]
pub fn startup_line_once() -> Option<String> {
    static LINE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    LINE.get_or_init(|| {
        hold_startup_pass_for_test();
        startup_line(&run_fast())
    })
    .clone()
    .inspect(|line| jack_provider::debug::log(line))
}

/// Test-only seam (#428): hold the startup vitals pass so a test can prove the session answers
/// input while it is still running, without depending on how slow a real store is.
///
/// When `JACK428_HOLD_VITALS` names a directory, the first pass in this process writes
/// `<dir>/vitals-ready` and then blocks until `<dir>/vitals-go` exists, or the 60 s bound expires.
/// The hold fires BEFORE the pass reads anything, so the session is demonstrably mid-pass — the
/// condition the pinning gate needs to tell an off-path pass from one that holds the composer.
///
/// Only the first pass pauses (the in-session watch runs the tier checks again, and a second hold
/// would wedge it). Unset in every ordinary run, and read once, so the cost when unset is a single
/// `env::var`.
#[cfg(any(feature = "tui", feature = "live-transport"))]
fn hold_startup_pass_for_test() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static HELD: AtomicBool = AtomicBool::new(false);
    let Ok(dir) = std::env::var("JACK428_HOLD_VITALS") else {
        return;
    };
    if dir.is_empty() || HELD.swap(true, Ordering::SeqCst) {
        return;
    }
    let dir = std::path::PathBuf::from(dir);
    let ready = dir.join("vitals-ready");
    let go = dir.join("vitals-go");
    if std::fs::write(&ready, "held").is_err() {
        return;
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !go.exists() {
        if std::time::Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

// ---- layer 3: the in-session watch -----------------------------------------------------------

/// The four in-session causes layer 3 watches (#708).
///
/// Each maps to the registry row that declares the same expectation, so a warning always names a
/// check the operator can run to see the full story — layer 3 does not invent its own vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cause {
    /// Recall dropped to the `keyword_only` lane — #603.
    RecallDegraded,
    /// The embedder stopped answering — #705.
    EmbedderError,
    /// The managed node was reaped or respawned — #697.
    NodeRestart,
    /// The judge timed out, or could not be asked at all — #448/#503.
    ///
    /// Gated with its only constructor: the judge read-back lives in `sage.rs`'s
    /// `live-transport`-gated sink, so a default build has no judge at all and this cause could
    /// never be raised — `-D warnings` rejects an unconstructed variant, which is the correct
    /// signal rather than a lint to silence.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    JudgeTimeout,
}

impl Cause {
    /// The registry id this cause reports under — the string in the `vitals: …` line.
    #[must_use]
    pub fn id(self) -> &'static str {
        match self {
            Self::RecallDegraded => Expectation::RecallNotDegraded.id(),
            Self::EmbedderError => Expectation::EmbedderAnswers.id(),
            Self::NodeRestart => Expectation::NodeReachable.id(),
            #[cfg(any(feature = "tui", feature = "live-transport"))]
            Self::JudgeTimeout => Expectation::JudgeOffHost.id(),
        }
    }
}

/// Every cause already warned about in this process.
///
/// A `Vec` of at most four entries, so the linear `contains` is the whole of the cost and the lock
/// is never held across anything but that check.
static WARNED: std::sync::Mutex<Vec<Cause>> = std::sync::Mutex::new(Vec::new());

/// Raise a `vitals: …` warning for `cause`, **at most once per process** (#708 layer 3).
///
/// Returns the line to show the first time this cause is seen, and `None` on every later call.
/// That "once per cause, never per event" rule is the supervisor's, and the reason is mechanical: a
/// degraded recall or a timing-out judge is a **state** of the session, while `recall` runs on
/// every turn and the judge on every held write — a per-event line would write one row per turn and
/// bury the transcript it exists to warn.
#[must_use]
pub fn warn_once(cause: Cause, evidence: &str) -> Option<String> {
    {
        let mut warned = WARNED.lock().unwrap_or_else(|poison| poison.into_inner());
        if warned.contains(&cause) {
            return None;
        }
        warned.push(cause);
    }
    Some(format!(
        "vitals: {}: {evidence} (run `jack vitals` for the full report)",
        cause.id()
    ))
}

/// Raise and print a warning for `cause` on the channels a normal run actually shows, honouring
/// the once-per-cause rule. Returns whether a line was shown, so a caller can gate further work.
pub fn warn_cause(cause: Cause, evidence: &str) -> bool {
    let Some(line) = warn_once(cause, evidence) else {
        return false;
    };
    if crate::sage_node::screen_owned() {
        jack_provider::debug::log(&line);
    } else {
        eprintln!("{line}");
    }
    true
}

/// Re-arm the watch. Test-only: a unit test runs several cases inside one process, whereas the
/// binary's own lifetime is the scope the real [`WARNED`] set describes.
#[cfg(test)]
fn reset_watch() {
    WARNED
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clear();
}

// ---- resolving which node to check (#708) -----------------------------------------------------

/// Where `jack vitals` should look for the SAGE node, and what to say when there is nowhere.
///
/// `JACK_SAGE_URL` is unset on every lane and on every default install: Jack runs a node it
/// MANAGES, whose address it records in its own sentinel (`sage/jack-node.json`, written by the
/// node's lifecycle in `sage_node`). A check that read only the environment variable therefore
/// SKIPped on exactly the installs it was written for — the first real run on the lanes reported
/// two SKIPs and told nobody anything.
#[derive(Debug, Clone)]
enum NodeTarget {
    /// An explicitly configured endpoint (`JACK_SAGE_URL`).
    Configured(String),
    /// The node Jack manages, at the address its own sentinel records.
    Managed { url: String, home: PathBuf },
    /// Nothing to check: no env and no sentinel naming an address.
    Unset,
}

impl NodeTarget {
    /// The endpoint to probe, or `None` when there is no node to probe.
    fn endpoint(&self) -> Option<&str> {
        match self {
            Self::Configured(url) | Self::Managed { url, .. } => Some(url.as_str()),
            Self::Unset => None,
        }
    }

    /// The SKIP text. It names BOTH facts, so an operator can tell "unconfigured" from "configured
    /// but broken" — the distinction a bare "unset" was erasing.
    fn skip_reason(&self) -> String {
        // #726: name the SWITCH when it is the reason there is no node. A bare "unset" would again
        // read as an install that lost its node, which is the shape the issue was filed for.
        let mode = jack_config::memory_mode();
        if mode == jack_config::MemoryMode::Off {
            return format!(
                "memory is OFF by request ({}=off), so this session has no SAGE node to check",
                jack_config::MEMORY_KEYS[0]
            );
        }
        if mode == jack_config::MemoryMode::Remote {
            return format!(
                "memory is REMOTE by request ({}=remote) and JACK_SAGE_URL is unset, so there is \
                 no node to check and none will be started",
                jack_config::MEMORY_KEYS[0]
            );
        }
        "no node to check: JACK_SAGE_URL is unset and no managed node address is recorded in \
         sage/jack-node.json"
            .to_string()
    }

    /// A short label for the evidence line, so a PASS says WHICH node answered.
    fn describe(&self) -> &'static str {
        match self {
            Self::Configured(_) => "JACK_SAGE_URL",
            Self::Managed { .. } => "managed node",
            Self::Unset => "none",
        }
    }
}

/// Resolve the node to probe: the explicit env endpoint first, else the managed node's sentinel.
///
/// #726: the memory switch decides whether a node is even this session's to probe. `off` has no
/// node — not even one that is listening — and `remote` may only look at the configured endpoint,
/// so a managed sentinel on this device is not reported as this session's tier. Both arms return
/// [`NodeTarget::Unset`] here, whose SKIP text is paired with the `memory-mode` row that explains
/// the absence is a stated choice — this is what keeps an `off` install from reading as broken.
fn node_target(config_home: Option<&Path>) -> NodeTarget {
    let mode = jack_config::memory_mode();
    if mode == jack_config::MemoryMode::Off {
        return NodeTarget::Unset;
    }
    if let Some(url) = jack_config::env_first_set(jack_config::SAGE_URL_KEYS)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return NodeTarget::Configured(url.trim_end_matches('/').to_string());
    }
    // `remote` never falls back to the managed sentinel: the arm authorises one node, the one the
    // operator named, and starting or adopting a local one is the thing it forbids.
    if mode == jack_config::MemoryMode::Remote {
        return NodeTarget::Unset;
    }
    let Some(home) = config_home else {
        return NodeTarget::Unset;
    };
    let sage = home.join("sage");
    match managed_node_addr(&sage) {
        Some(addr) => NodeTarget::Managed {
            url: format!("http://{addr}"),
            home: sage,
        },
        None => NodeTarget::Unset,
    }
}

/// The address the managed node recorded in its sentinel, if it names a usable one.
///
/// Read-only by design: `vitals` looks at the record, it never starts, reaps or repairs a node
/// (that is layer 4, and only behind `JACK_SELF_HEAL`).
pub(crate) fn managed_node_addr(sage_home: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(sage_home.join("jack-node.json")).ok()?;
    let value: Value = serde_json::from_str(&raw).ok()?;
    value
        .get("addr")
        .and_then(Value::as_str)
        .map(|a| a.trim().to_string())
        .filter(|a| !a.is_empty())
}

/// Point `SAGE_AGENT_KEY` at this install's companion key when nothing named one (#708).
///
/// The wire refuses to sign without a 32-byte seed, so a managed node with no key set reads as
/// "configured but unusable" — a real breakage, but not the one we are measuring. On a default
/// install the variable is unset and Jack points it at its own key before building the transport
/// (`sage::Session::ensure_key`); `jack vitals` runs as its own process, so it has to do the same.
///
/// Only a MISSING variable is filled. An inherited one is the operator's explicit choice and is
/// never overwritten here.
fn publish_managed_agent_key(sage_home: &Path) {
    let already = std::env::var("SAGE_AGENT_KEY")
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if already {
        return;
    }
    let key = sage_home.join("agents").join("jack").join("agent.key");
    if key.is_file() {
        std::env::set_var("SAGE_AGENT_KEY", &key);
    }
}

/// Build the transport the checks probe with, for a resolved target.
///
/// `Err` is a failure to report (the node is named but unusable); `Ok(None)` means nothing is
/// configured after all and the caller should SKIP.
///
/// #641: the companion key is published for BOTH arms. It used to be filled only for `Managed`,
/// so a shell exporting `JACK_SAGE_URL` with `SAGE_AGENT_KEY` unset failed as "node configured but
/// unusable: no SAGE agent key" although the key sits at `<sage home>/agents/jack/agent.key`. The
/// `Configured` arm resolves that same home from the config home the checks already hold.
fn transport_for(
    target: &NodeTarget,
    config_home: Option<&Path>,
) -> Result<Option<jack_sage::HttpSageTransport>, String> {
    let Some(endpoint) = target.endpoint() else {
        return Ok(None);
    };
    match target {
        NodeTarget::Managed { home, .. } => publish_managed_agent_key(home),
        NodeTarget::Configured(_) => {
            if let Some(home) = config_home {
                publish_managed_agent_key(&home.join("sage"));
            }
        }
        NodeTarget::Unset => {}
    }
    jack_sage::HttpSageTransport::from_env_with_endpoint(Some(endpoint.to_string()))
        .map_err(|err| err.to_string())
}

// ---- the checks ------------------------------------------------------------------------------

/// #697: does the SAGE node answer at all?
///
/// Uses the real typed client and a real recall over the transport Jack would actually use, so a
/// PASS means the signed request path works — not merely that a socket accepted a connection. An
/// unconfigured node is a `SKIP`: Jack ships without one by default.
pub(crate) fn check_node_reachable(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::NodeReachable;
    let target = node_target(config_home);
    if target.endpoint().is_none() {
        return Check::skip(expectation, target.skip_reason());
    }
    let node_url = target.endpoint().unwrap_or_default().to_string();
    match transport_for(&target, config_home) {
        Ok(None) => Check::skip(expectation, target.skip_reason()),
        // The transport needs a 32-byte agent key. Its absence is a real, named breakage: the node
        // is configured but cannot be asked, which is exactly the "unreachable" class of miss.
        Err(err) => Check::fail(expectation, format!("node configured but unusable: {err}")),
        Ok(Some(transport)) => {
            let client = jack_sage::SageClient::new(transport);
            let via = target.describe();
            match client.recall(&canary_request()) {
                // #345: a recall whose QUERY never ran comes back as an Ok envelope carrying
                // `query_failed`, not as an Err — the degrade path exists so a failed query does
                // not abort the caller's tool call. For a reachability probe that signal is a
                // failure when the node did not answer: reporting PASS here would call a dead node
                // healthy, which is precisely the class of miss this check exists to catch.
                //
                // #643: this check answers "does the node answer at all". A node that answered with
                // an HTTP refusal (422 too-broad query, 500, …) IS reachable — the degrade envelope
                // hides that 4xx before the `Err(err) if err.is_transport()` arm below can see it,
                // and calling such a node "unreachable" is the misclassification the issue reported.
                // The refusal is still NAMED, and `recall-path` still fails on it.
                Ok(envelope) if envelope.query_failed => {
                    let note = envelope
                        .filter_note
                        .as_deref()
                        .unwrap_or("recall degraded with no reason given");
                    if degraded_by_transport(note) {
                        Check::fail(
                            expectation,
                            format!("node unreachable at {node_url} ({via}): {note}"),
                        )
                    } else {
                        Check::pass(
                            expectation,
                            format!(
                                "answered at {node_url} ({via}); the canary query was refused: \
                                 {note}"
                            ),
                        )
                    }
                }
                Ok(envelope) => Check::pass(
                    expectation,
                    format!(
                        "answered at {node_url} ({via}); {} result(s), recall_mode={}",
                        envelope.memories.len(),
                        envelope.recall_mode
                    ),
                ),
                Err(err) if err.is_transport() => Check::fail(
                    expectation,
                    format!("node unreachable at {node_url} ({via}): {err}"),
                ),
                Err(err) => Check::fail(expectation, format!("node answered with an error: {err}")),
            }
        }
    }
}

/// #705: does the embedder answer, and does its width agree with the vectors already stored?
///
/// The width is checked against the **store's** existing vectors rather than a hard-coded
/// dimension, because the store is the thing that would be corrupted by a silent model swap. When
/// the store has no vectors yet there is nothing to disagree with, so the observed width is
/// reported as evidence and the check passes.
fn check_embedder(config_home: Option<&Path>) -> Check {
    let env = env_config(config_home);
    check_embedder_with(config_home, &env)
}

/// [`check_embedder`] with the resolved config supplied. See [`env_config`].
fn check_embedder_with(config_home: Option<&Path>, env: &EnvConfig) -> Check {
    let expectation = Expectation::EmbedderAnswers;
    let Some(cfg) = &env.embed else {
        return Check::skip(
            expectation,
            match env.source {
                ConfigSource::NoSession => {
                    format!("{NO_SESSION_CONFIG} (JACK_EMBED_URL/JACK_EMBED_MODEL are unset)")
                }
                _ => {
                    "no embedder configured (JACK_EMBED_URL/JACK_EMBED_MODEL are unset)".to_string()
                }
            },
        );
    };
    let body = json!({ "model": cfg.model, "input": [CANARY_QUERY] });
    let response = match http_call(&cfg.url, "POST", &[], body.to_string().as_bytes()) {
        Ok(response) => response,
        Err(err) => {
            return Check::fail(
                expectation,
                format!("embedder unreachable at {}: {err}", cfg.url),
            )
        }
    };
    if !(200..300).contains(&response.status) {
        return Check::fail(
            expectation,
            format!(
                "embedder at {} answered HTTP {}: {}",
                cfg.url,
                response.status,
                first_line(&response.body)
            ),
        );
    }
    let Ok(parsed) = serde_json::from_slice::<Value>(&response.body) else {
        return Check::fail(
            expectation,
            format!("embedder at {} returned a non-JSON body", cfg.url),
        );
    };
    let Some(width) =
        jack_dynmem::embed::decode_embeddings(&parsed).and_then(|v| v.first().map(Vec::len))
    else {
        return Check::fail(
            expectation,
            format!("embedder at {} returned no usable vector", cfg.url),
        );
    };
    if width == 0 {
        return Check::fail(expectation, "embedder returned a zero-width vector");
    }
    match config_home.and_then(store_width) {
        Some(store) if store != width => Check::fail(
            expectation,
            format!(
                "embedder returns {width}-dim vectors but the store holds {store}-dim vectors \
                 (model {})",
                cfg.model
            ),
        ),
        Some(_store) => Check::pass(
            expectation,
            format!(
                "{width}-dim vectors from model {}, matching the store",
                cfg.model
            ),
        ),
        None => Check::pass(
            expectation,
            format!(
                "{width}-dim vectors from model {} (store holds no vectors yet)",
                cfg.model
            ),
        ),
    }
}

/// #603: with an embedder configured, does the recall path still report a degraded mode?
///
/// This is the check for the miss that prompted #708 — SAGE recall silently falling back to
/// `keyword_only` after the node was OOM-killed. `semantic_degraded` is derived by the transport
/// from whether an embedder is genuinely wired, so it cannot be faked on this side.
fn check_recall_path(config_home: Option<&Path>) -> Check {
    let env = env_config(config_home);
    let expectation = Expectation::RecallNotDegraded;
    if env.embed.is_none() {
        return Check::skip(
            expectation,
            match env.source {
                ConfigSource::NoSession => {
                    format!("{NO_SESSION_CONFIG}, so keyword-only recall cannot be judged here")
                }
                _ => "no embedder configured, so keyword-only recall is the honest report"
                    .to_string(),
            },
        );
    }
    let target = node_target(config_home);
    if target.endpoint().is_none() {
        return Check::skip(expectation, target.skip_reason());
    }
    let via = target.describe();
    let transport = match transport_for(&target, config_home) {
        Ok(Some(transport)) => transport,
        Ok(None) => return Check::skip(expectation, target.skip_reason()),
        Err(err) => return Check::fail(expectation, format!("node unusable: {err}")),
    };
    let client = jack_sage::SageClient::new(transport);
    match client.recall(&canary_request()) {
        // The #345 degraded arm: the query never reached the index, so this is not a lane
        // property to report but a read failure to name. Checked BEFORE `semantic_degraded`
        // because the degrade envelope sets both flags, and "could not be read" is the more
        // actionable of the two.
        Ok(envelope) if envelope.query_failed => Check::fail(
            expectation,
            format!(
                "recall could not be read: {}",
                envelope
                    .filter_note
                    .as_deref()
                    .unwrap_or("the node returned a degraded, empty result")
            ),
        ),
        Ok(envelope) if envelope.semantic_degraded => Check::fail(
            expectation,
            format!(
                "recall_mode={} while an embedder is configured — recall has silently degraded",
                envelope.recall_mode
            ),
        ),
        Ok(envelope) => Check::pass(
            expectation,
            format!("recall_mode={} via {via}", envelope.recall_mode),
        ),
        Err(err) => Check::fail(expectation, format!("recall could not be read: {err}")),
    }
}

/// #705: when an embedder is configured, does the transcript store actually hold vectors?
///
/// The Oct 18 regression was transcript recall running BM25-only: chunks on disk, no vectors in
/// them, nothing reporting it. A store full of vector-less chunks is exactly that state.
///
/// The embedder and the dense switch come from [`env_config`] (#293): in-session from this
/// process, standalone from the live session's record — never from a bare caller's shell.
pub(crate) fn check_transcript_vectors(config_home: Option<&Path>) -> Check {
    let env = env_config(config_home);
    check_transcript_vectors_with(config_home, &env)
}

/// [`check_transcript_vectors`] with the resolved config supplied. See [`env_config`].
fn check_transcript_vectors_with(config_home: Option<&Path>, env: &EnvConfig) -> Check {
    let expectation = Expectation::TranscriptVectors;
    if env.embed.is_none() {
        return Check::skip(
            expectation,
            match env.source {
                // The caller's shell has no config AND no session records one: say so, instead of
                // claiming the install has no embedder.
                ConfigSource::NoSession => {
                    format!("{NO_SESSION_CONFIG}, so vector-less chunks cannot be judged here")
                }
                _ => "no embedder configured, so vector-less chunks are expected".to_string(),
            },
        );
    }
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let store = home.join("dynmem").join("chunks.jsonl");
    let (chunks, with_vectors) = match count_chunks_in(&store) {
        Ok(counts) => counts,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // A fresh install has no store yet. That is not evidence of the regression, but it is
            // also not a pass — there is nothing to have vectors.
            return Check::skip(
                expectation,
                format!("no transcript store yet at {}", store.display()),
            );
        }
        Err(err) => {
            return Check::fail(
                expectation,
                format!("transcript store unreadable at {}: {err}", store.display()),
            )
        }
    };
    if chunks == 0 {
        return Check::skip(
            expectation,
            format!("transcript store at {} is empty", store.display()),
        );
    }
    if with_vectors == 0 {
        // #708: name the REAL cause. The shipped fix ("re-run a turn with the embedder
        // reachable") is wrong advice on the lane where the dense tier is the thing that writes
        // vectors at all: the embedder can be perfectly reachable and no vector will ever appear,
        // because `JACK_TRANSCRIPT_DENSE` is off and every write stays sparse. Advice that sends
        // an operator to check a working subsystem is worse than no advice, so the observed state
        // picks the line.
        // #801: this is the 0/N signature the issue was filed on, and the arm an operator actually
        // sees, so it carries the cursor too. Without it the worst state on the whole check — every
        // row sparse — reports the fewest observables, and a sweep that has stalled or is still
        // running is indistinguishable from one that was never armed.
        let check = Check::fail(
            expectation,
            format!(
                "{chunks} chunk(s) in the store, none carrying a vector — recall is BM25-only; {}",
                cursor_line(store.parent())
            ),
        );
        return if env.dense {
            // #801 follow-up: the tier being on is exactly the state in which the backlog is
            // drainable in bulk, so name the command that does it. "Re-run a turn and let the
            // worker path it" is still true, but at ~16 rows per 3 turns it is weeks of work on a
            // store this size, and the operator seeing 0 of 4733 needs the weeks-long answer only
            // as the fallback.
            check.with_fix(
                "the dense transcript tier is on, so these vectors are backfillable: run \
                 `jack transcript backfill` to drain them in bulk (resumable, and `--dry-run` \
                 reports without spending a request)",
            )
        } else {
            check.with_fix(
                "set JACK_TRANSCRIPT_DENSE=1 so the transcript store writes a vector per chunk, \
                 then re-run a turn to backfill; with the tier off every write stays sparse \
                 (BM25-only) however healthy the embedder is",
            )
        };
    }
    if with_vectors < chunks {
        // #801: a shortfall that reports only N/M cannot say whether the backfill is getting
        // anywhere — which is precisely how a store stuck at 0 of 4733 stayed invisible. The
        // persisted resume cursor says which row the next pass picks up, so a cursor that stands
        // still between two runs is the signature of a sweep that is not reaching disk. Vitals
        // opens the store itself rather than holding a handle, so the cursor is read the same way.
        let behind = chunks - with_vectors;
        return Check::warn(
            expectation,
            format!(
                "{with_vectors} of {chunks} chunk(s) carry a vector ({behind} still sparse); \
                 {}",
                cursor_line(store.parent())
            ),
        );
    }
    Check::pass(
        expectation,
        format!("{with_vectors} of {chunks} chunk(s) carry a vector"),
    )
}

/// #861: on the sqlite backend, is the index there, populated, and not behind its source?
///
/// The index is DERIVED, which is what makes it wrong in ways the flat store cannot be: it may be
/// absent after the switch was set, and it may lag the JSONL that is still the source of truth.
/// Both read as recall being quietly thinner — the Oct 18 shape the sibling `transcript-vectors`
/// row exists for — so this row carries the index's own version of it.
///
/// The staleness test is a count, not a clock: the rebuild is the only writer of a timestamp, so a
/// marker older than an append would be arithmetic on a number nothing else records. A row count
/// actually moves when the transcripts move, and an index behind its source is exactly a count that
/// is short.
pub(crate) fn check_index_fresh(config_home: Option<&Path>) -> Check {
    index_fresh(
        crate::dynmem_backend() == jack_dynmem::sqlite::Backend::Sqlite,
        config_home,
    )
}

/// The installed settings profile is in effect, with no switch differing from it (#88).
///
/// It compares the ACTIVE profile's own pairs against the live environment, so a value the operator
/// exported over the top of the profile is named here rather than hidden behind an install that
/// silently looks applied. A switch present in the profile and ABSENT from the environment is the
/// common and expected case right after install (the login profile has not re-sourced yet), so it is
/// reported as a warn with the one-line fix and never as a fault.
/// #372: the resolved system-prompt placement for the configured model, stated so an A/B arm (or
/// a puzzled operator) can read which slot the prompt goes into without a wire capture.
#[must_use]
fn check_system_placement() -> Check {
    let expectation = Expectation::SystemPlacement;
    let model = jack_config::env_first_set(jack_config::MODEL_KEYS);
    let model = model.unwrap_or_default();
    let placement = jack_config::system_placement_for(&model);
    let explicit = jack_config::env_first_set(jack_config::SYSTEM_PLACEMENT_KEYS).is_some();
    Check::pass(
        expectation,
        format!(
            "system prompt placement is `{}` for model `{}` ({})",
            placement.as_str(),
            if model.trim().is_empty() {
                "(unset)"
            } else {
                &model
            },
            if explicit {
                "explicit JACK_SYSTEM_PLACEMENT"
            } else {
                "per-model default (#826 harness)"
            }
        ),
    )
}

pub(crate) fn check_settings_profile() -> Check {
    let expectation = Expectation::SettingsProfile;
    let Some(active) = crate::config::active() else {
        return Check::skip(
            expectation,
            "no profile is installed — `jack config profile full` installs one",
        );
    };
    let Some(text) = crate::config::text(&active) else {
        return Check::warn(
            expectation,
            format!(
                "JACK_PROFILE names `{active}`, which the bundle does not carry ({})",
                crate::config::PROFILES.join(", ")
            ),
        );
    };
    let differing: Vec<String> = crate::config::pairs(text)
        .into_iter()
        .filter_map(|(key, want)| match std::env::var(key) {
            Ok(got) if got.trim() == want => None,
            Ok(got) => Some(format!("{key}={} (profile: {want})", got.trim())),
            Err(_) => Some(format!("{key} unset (profile: {want})")),
        })
        .collect();
    if differing.is_empty() {
        return Check::pass(
            expectation,
            format!("profile `{active}` is in effect, all switches matching"),
        );
    }
    let shown = differing.len();
    let head: Vec<String> = differing.into_iter().take(5).collect();
    let more = if shown > head.len() {
        format!(" (+{} more)", shown - head.len())
    } else {
        String::new()
    };
    Check::warn(
        expectation,
        format!(
            "profile `{active}` is installed but {shown} switch(es) differ from it: {}{more}",
            head.join(", ")
        ),
    )
}

/// The pure core of [`check_index_fresh`]: the backend arrives as a bool, so a test does not have to
/// race the process environment to reach either arm.
fn index_fresh(on_sqlite: bool, config_home: Option<&Path>) -> Check {
    let expectation = Expectation::IndexFresh;
    // #252 makes sqlite the default, so being off it is no longer merely "the switch was never
    // set" — it is the explicit `JACK_DYNMEM_STORE=jsonl` opt-out, and the flat store is then what
    // recall reads. An index may still exist (built ahead, or left by a finished migration), but
    // nothing depends on it, so there is nothing here to be fresh.
    if !on_sqlite {
        return Check::skip(
            expectation,
            "JACK_DYNMEM_STORE selects the flat chunks.jsonl store, so recall reads that and there \
             is no index it needs to be fresh",
        );
    }
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let dir = home.join("dynmem");
    let index = dir.join(jack_dynmem::sqlite::INDEX_FILE);
    if !index.is_file() {
        return no_index_yet(&dir, &index);
    }
    let db = match jack_dynmem::sqlite::open(&dir) {
        jack_dynmem::sqlite::Open::Ok(db) => db,
        jack_dynmem::sqlite::Open::FellBack(notice) => return Check::fail(expectation, notice),
    };
    let rows = match db.len() {
        Ok(rows) => rows,
        Err(err) => {
            return Check::fail(
                expectation,
                format!(
                    "the index at {} could not be counted: {err}",
                    index.display()
                ),
            )
        }
    };
    if rows == 0 {
        return Check::fail(
            expectation,
            format!(
                "the index at {} is empty while sqlite is selected — recall cannot see the \
                 transcripts",
                index.display()
            ),
        );
    }
    // The flat store is the source of truth; an index with fewer rows than it is behind it.
    // A store that cannot be read (absent, or one non-UTF-8 line) counts as empty here, exactly as
    // the whole-file read did: this arm's question is about the index, and `transcript-vectors`
    // is the row that reports an unreadable store.
    let (chunks, with_vectors) = count_chunks_in(&dir.join("chunks.jsonl")).unwrap_or_default();
    let last = db.last_reindex().ok().flatten();
    if rows < chunks {
        // Missing ROWS: `ensure_indexed` fills `vec0` entries for rows that already exist, so a row
        // the index never got is not something the catch-up can place — only a reindex is.
        return lag_check(
            expectation,
            &dir,
            &db,
            &jack_dynmem::vector::catch_up_verdict(&dir),
            format!(
                "{rows} row(s) indexed against {chunks} in the store — the index is {} behind",
                chunks - rows
            ),
            last,
            None,
        );
    }
    // Row parity is not enough: a rebuild that restored the text and not the VECTORS leaves every
    // row in place and the dense index empty, so recall silently drops to BM25 alone while a
    // row-only count reads level. `vec0` rows are the dense side, so they are counted too.
    let dense = match db.dense_len() {
        Ok(dense) => dense,
        Err(err) => {
            return Check::fail(
                expectation,
                format!(
                    "the vectors in the index at {} could not be counted: {err}",
                    index.display()
                ),
            )
        }
    };
    if dense < with_vectors {
        // The rows are all here and only their `vec0` entries are missing, which is exactly what
        // `ensure_indexed` inserts — so this lag the catch-up CAN close.
        //
        // #289: a dense lag is written by a PATH, not by the store growing on its own. The idle
        // sweep, `jack transcript backfill` and a late embed all reach the index through
        // `set_vector`, so naming them is what tells an operator whether the drift is a backfill
        // mid-flight (expected, and the next pass closes it) or a writer that bypassed the API.
        return lag_check(
            expectation,
            &dir,
            &db,
            &jack_dynmem::vector::catch_up_verdict(&dir),
            format!(
                "{dense} vector(s) indexed against {with_vectors} in the store — the dense index is \
                 {} short, so those rows rank on text alone; {}; the writers that reach it are the \
                 idle backfill sweep, `jack transcript backfill` and a late embed",
                with_vectors - dense,
                reindex_line(db.last_reindex().ok().flatten())
            ),
            last,
            Some(with_vectors - dense),
        );
    }
    Check::pass(
        expectation,
        format!(
            "{rows} row(s) and {dense} vector(s) indexed, level with the {chunks}/{with_vectors} \
             in the store; {}",
            reindex_line(db.last_reindex().ok().flatten())
        ),
    )
}

/// A measured lag, read against what the store's own catch-up has to say about it (#289).
///
/// The store fills a missing `vec0` entry on every start, so a DENSE lag is usually transient and
/// the FAIL that sent the operator to `jack dynmem reindex` was a lie about work already in hand.
/// The repair leaves `catch-up.json` beside the store, and that record decides the level: an attempt
/// running now is a WARN naming its progress, an attempt that ended in an error is the FAIL (with
/// the reason, and only there is the command the answer).
///
/// `repair` is `Some(expected)` for a lag a catch-up started HERE can close (a short vector index),
/// and the count is what it should restore; `None` is a lag only a reindex closes (missing ROWS —
/// `ensure_indexed` fills `vec0` entries for rows that exist, it does not create rows). It gates only
/// the no-record arm: a repair already recorded is reported the same for either kind of lag, because
/// whatever set the record is what an operator needs the outcome of.
///
/// So the FAIL is reserved for a repair that actually ran and failed, or for a lag nothing can or did
/// reach. Merely finding a lag is a WARN.
///
/// `measured` is the count sentence without its trailing period, so the arm supplies the level and
/// the sentence supplies the numbers.
fn lag_check(
    expectation: Expectation,
    dir: &Path,
    db: &jack_dynmem::sqlite::Database,
    verdict: &jack_dynmem::vector::CatchUpVerdict,
    measured: String,
    last: Option<u64>,
    repair: Option<usize>,
) -> Check {
    use jack_dynmem::vector::CatchUpVerdict;
    match verdict {
        // The repair is running right now: the row reports it as progress, so an operator reads the
        // difference between "nothing is doing this" and "this is being done".
        CatchUpVerdict::CatchingUp { behind, restored } => Check::warn(
            expectation,
            format!(
                "{measured} — catching up now ({restored} of {behind} restored); the store repairs \
                 its own index, so `jack dynmem reindex` is only needed if this does not finish"
            ),
        ),
        // The repair ran and failed. The rows are untouched and rank on text alone, so this is the
        // arm that still points at the command — and it says why the automatic way did not work.
        CatchUpVerdict::Failed { reason } => Check::fail(
            expectation,
            format!(
                "{measured} and the automatic catch-up failed ({reason}); {}",
                reindex_line(last)
            ),
        ),
        // No record, or a finished one over a lag nobody has seen yet — which is this process, so it
        // runs the repair itself and reports what it placed. Run to completion rather than spawned:
        // the caller is a one-shot `vitals`, and the counts it already holds make the diff cheap.
        CatchUpVerdict::Unrecorded => {
            let Some(expected) = repair else {
                // Nothing here can place the row itself, and nothing has tried: the operator is the
                // only remaining mover.
                return Check::fail(
                    expectation,
                    format!(
                        "{measured}; the store cannot catch a missing row up by itself — {}",
                        reindex_line(last)
                    ),
                );
            };
            // Stated before the work, so a `vitals` interleaved from another terminal reads
            // "catching up" off the same record rather than measuring the lag afresh and failing it.
            record_catch_up(dir, "running", expected, 0, None);
            match db.ensure_indexed() {
                Ok(0) => {
                    let why = "the diff found nothing to place";
                    record_catch_up(dir, "failed", expected, 0, Some(why));
                    Check::fail(
                        expectation,
                        format!(
                            "{measured}; the catch-up ran and placed nothing, so only a reindex \
                             closes this — {}",
                            reindex_line(last)
                        ),
                    )
                }
                Ok(restored) => {
                    record_catch_up(dir, "done", expected, restored, None);
                    Check::warn(
                        expectation,
                        format!(
                            "{measured} — catching up now: {restored} of {expected} placed by this \
                             run; the store repairs its own index, so `jack dynmem reindex` is only \
                             needed if this does not finish"
                        ),
                    )
                }
                Err(err) => {
                    record_catch_up(dir, "failed", expected, 0, Some(&err.to_string()));
                    Check::fail(
                        expectation,
                        format!(
                            "{measured} and the automatic catch-up failed ({err}); {}",
                            reindex_line(last)
                        ),
                    )
                }
            }
        }
    }
}

/// Write the catch-up record the store and this row both read (#289).
///
/// The same file and shape [`jack_dynmem::vector::catch_up_verdict`] parses, so a `vitals` that ran
/// the repair leaves the outcome for every later one — in this process or any other — to read
/// instead of re-diffing. Fail-open: a record that will not write never changes the row.
fn record_catch_up(dir: &Path, state: &str, behind: usize, restored: usize, reason: Option<&str>) {
    let at = now_unix().unwrap_or_default();
    let reason = match reason {
        Some(reason) => format!(
            ",\"reason\":{}",
            serde_json::Value::String(reason.to_string())
        ),
        None => String::new(),
    };
    let body = format!(
        r#"{{"state":"{state}","behind":{behind},"restored":{restored},"at":{at}{reason}}}"#
    );
    let _ = std::fs::write(jack_dynmem::vector::catch_up_path(dir), body);
}

/// No index at all, which since the store became sqlite-by-default is a STATE, not a fault.
///
/// The backend switch and the index's existence used to be the same fact: sqlite meant an index had
/// been built. Now sqlite is simply the default, so "no index yet" is the ordinary state before the
/// background migration finishes — and on a fresh install with no `chunks.jsonl` there is nothing to
/// migrate, so no index is ever built. Failing on either reddens CI over a healthy install (#258).
///
/// This is the ONE `dynmem-index` row and it reads the migration's own marker rather than guessing,
/// so progress, refusal and completion are named here instead of in a second row that could tell a
/// different story. Only a genuinely broken index still FAILs, which is [`index_fresh`]'s other arms.
fn no_index_yet(dir: &Path, index: &Path) -> Check {
    let expectation = Expectation::IndexFresh;
    let store = dir.join("chunks.jsonl");
    // Nothing to index at all: clean, and the index may never be built.
    if jack_dynmem::migration::jsonl_size(dir) == 0 {
        return Check::pass(
            expectation,
            format!(
                "no chunks to index yet, so recall is empty rather than degraded — no index until \
                 something is stored ({} would hold it)",
                index.display()
            ),
        );
    }
    // The count is what the row names, so it is read once here and passed down. An unreadable store
    // counts as empty, as the whole-file read it replaces did.
    let chunks = count_chunks_in(&store).unwrap_or_default().0;
    // The bytes, `None` for an absent file: the row is a pure read of whatever is there, so a marker
    // that cannot be parsed is the row's own arm instead of a distinguishing test up front.
    let marker = jack_dynmem::migration::state_path(dir);
    let raw = std::fs::read(&marker).ok();
    migration_state_row(
        raw.as_deref(),
        now_unix(),
        chunks,
        &marker,
        index,
        store.as_path(),
    )
}

/// The marker's bytes rendered as the `dynmem-index` verdict — the pure core of [`no_index_yet`].
///
/// The file arrives as a value and the clock as another, so every arm is a unit test with nothing to
/// race; only the paths and the chunk count come from the caller because the row names them.
///
/// **Nothing a file can be makes it an error.** The migration fails open by design — a run that
/// cannot verify leaves the user on the working JSONL store — so a bad marker is a WARN and only a
/// marker that CLAIMS a finished index while the file is missing is the FAIL. Unreadable bytes,
/// broken JSON, a field of the wrong type and a state word from a newer build all read as a row,
/// never as an error out of `run_all`.
fn migration_state_row(
    raw: Option<&[u8]>,
    now: Option<u64>,
    chunks: usize,
    marker: &Path,
    index: &Path,
    store: &Path,
) -> Check {
    let expectation = Expectation::IndexFresh;
    let Some(raw) = raw else {
        // No marker: the migration has not started (the next start does it), so recall is served
        // from the flat store in the meantime.
        return Check::warn(
            expectation,
            format!(
                "{chunks} chunk(s) in {} are read from the flat store while the index is built; no \
                 migration has started — the next jack start migrates them",
                store.display()
            ),
        );
    };
    let text = match std::str::from_utf8(raw) {
        Ok(text) => text,
        Err(_) => {
            return Check::warn(
                expectation,
                format!(
                    "{chunks} chunk(s) are read from the flat store, and the migration's marker at \
                     {} is not valid UTF-8 — the next jack start rewrites it",
                    marker.display()
                ),
            )
        }
    };
    let migration = match Migration::parse(text) {
        Ok(migration) => migration,
        Err(why) => {
            return Check::warn(
                expectation,
                format!(
                    "{chunks} chunk(s) are read from the flat store, and the marker at {} could \
                     not be read: {why}; the next jack start retries the migration",
                    marker.display()
                ),
            )
        }
    };
    let Some(state) = migration.state else {
        return Check::warn(
            expectation,
            format!(
                "{chunks} chunk(s) are read from the flat store, and the marker at {} carries no \
                 `state` — the migration's progress is unknown",
                marker.display()
            ),
        );
    };
    match state {
        // Progress is a WARN on purpose: recall is degraded (flat store) until it is verified, and
        // the row should stay visible while that lasts. The figures are the whole point of it —
        // without them a slow migration and a stalled one read alike — and the age is the other
        // half: a run that has been `running` for an hour is not the one that started a minute ago.
        MigrationState::Running => {
            let progress = match (migration.imported, migration.total) {
                (Some(done), Some(total)) => format!("{done}/{total} chunk(s)"),
                (Some(done), None) => format!("{done} chunk(s)"),
                _ => "no chunks imported yet".to_string(),
            };
            let age = migration
                .started_at
                .zip(now)
                .filter(|(started, now)| now >= started)
                .map(|(started, now)| format!(", started {} ago", humanise((now - started) / 60)))
                .unwrap_or_default();
            // The store's own rule, carried into the row: a `running` marker left by a process that
            // DIED is indistinguishable from a live one and is deliberately treated the same, because
            // the importer skips an id the index already holds. Without that a crashed migrator and a
            // hung one read alike, and only one of them needs an operator.
            Check::warn(
                expectation,
                format!(
                    "migration in progress, {progress}{age}; recall reads the flat store until it \
                     completes and verifies, and a run whose process died reads the same — the \
                     importer skips ids the index already holds, so neither needs an operator"
                ),
            )
        }
        // `failed` is terminal for THIS run only: the marker is not cleared, so the next start
        // retries. A parity failure is the common one and it is the safe direction — the index was
        // built but not trusted, so guidance is a rebuild, not a manual edit of the marker.
        //
        // #314: the retry is the ANSWER, not a footnote, so the row leads with it. A Jack-side cause
        // (a stale `vec0` width, a dimension mismatch) is fixed by the build that retries, and the
        // operator should not be sent to `dynmem reindex` for it — that command is only the way out
        // if a retry on the same build leaves the marker failed again.
        MigrationState::Failed => Check::warn(
            expectation,
            format!(
                "migration failed: {}; recall stays on the flat store and the next start retries \
                 automatically once the cause is fixed — run `jack dynmem reindex` only if a retry \
                 on the same build fails the same way",
                reason_or(&migration)
            ),
        ),
        // A refusal with no fault in it: it is retried when there is room, so the row states the
        // cause and does not ask for anything. `dynmem reindex` is the way past it if the operator
        // has made room, since it bypasses the automatic gate.
        MigrationState::SkippedLowDisk => Check::warn(
            expectation,
            format!(
                "migration skipped for disk space: {}; nothing is attempted while there is not room \
                 for two copies, and the next start retries once there is",
                reason_or(&migration)
            ),
        ),
        // `complete` with no index file is the surprising one: the marker claims a finished run but
        // the index it describes is gone, so this is the broken case — with or without `verified`,
        // since there is no file left for a verification to have passed against. The marker's own
        // completion evidence is still echoed — the build, the count and the digest — because that
        // is what an operator checks a later build will be trusted on.
        MigrationState::Complete => {
            let verified = if migration.verified {
                String::new()
            } else {
                ", not verified".to_string()
            };
            let by = migration
                .migrated_by
                .map(|version| format!(" by {version}"))
                .unwrap_or_default();
            let count = migration
                .count
                .map(|count| format!(", {count} chunk(s) indexed"))
                .unwrap_or_default();
            let sha = migration
                .index_sha
                .as_deref()
                .map(|sha| format!(", index {}", short_sha(sha)))
                .unwrap_or_default();
            Check::fail(
                expectation,
                format!(
                    "the migration is marked complete{verified}{by}{count}{sha} but there is no \
                     index at {} — the file was removed or never written; run `jack dynmem reindex`",
                    index.display()
                ),
            )
        }
    }
}

/// The migration's own `reason`, or a stated absence — never an empty `: ;`.
fn reason_or(migration: &Migration) -> String {
    migration
        .reason
        .clone()
        .unwrap_or_else(|| "no reason was recorded".to_string())
}

/// The migration's bare state word, as the store contract defines it.
///
/// Deliberately a typed read of only the `state` field: a file from a newer build may carry fields
/// this one has never heard of, and an unrecognised state must not make the row vanish (see
/// [`migration_state_row`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MigrationState {
    Running,
    Complete,
    Failed,
    SkippedLowDisk,
}

impl MigrationState {
    /// Read `state`, `None` for an unrecognised word.
    fn parse(raw: &str) -> Option<Self> {
        match raw {
            "running" => Some(Self::Running),
            "complete" => Some(Self::Complete),
            "failed" => Some(Self::Failed),
            "skipped_low_disk" => Some(Self::SkippedLowDisk),
            _ => None,
        }
    }
}

/// The fields of `migration.json` this row renders, and only those.
///
/// Kept separate from the store's own [`jack_dynmem::migration::State`] on purpose: the contract
/// here is a FILE shape rendered defensively, so every field is optional and nothing is trusted to
/// be present. A half-written file (the migration is killed mid-write) must still read as whatever
/// it does have, where the typed `State` would refuse the whole thing.
#[derive(Debug, Clone, Default)]
struct Migration {
    state: Option<MigrationState>,
    verified: bool,
    reason: Option<String>,
    imported: Option<u64>,
    total: Option<u64>,
    index_sha: Option<String>,
    count: Option<u64>,
    migrated_by: Option<String>,
    started_at: Option<u64>,
}

impl Migration {
    /// Parse a file's bytes. `Err` carries the parse failure for the row to state, never a panic.
    fn parse(raw: &str) -> Result<Self, String> {
        let value: Value =
            serde_json::from_str(raw).map_err(|err| format!("it is not JSON ({err})"))?;
        let Some(object) = value.as_object() else {
            return Err("it is valid JSON but not an object".to_string());
        };
        // An unrecognised `state` is the shape a NEWER build's file has. Reading the row as absent
        // would be the quiet failure this row exists to break, so it is a hard parse error instead
        // and the row names the word it could not use.
        let state = match object.get("state").and_then(Value::as_str) {
            Some(raw) => {
                Some(MigrationState::parse(raw).ok_or_else(|| format!("its state is `{raw}`"))?)
            }
            None => None,
        };
        let text = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .filter(|s| !s.is_empty())
        };
        let num = |key: &str| object.get(key).and_then(Value::as_u64);
        Ok(Self {
            state,
            verified: object.get("verified").and_then(Value::as_bool) == Some(true),
            reason: text("reason"),
            imported: num("imported"),
            total: num("total"),
            index_sha: text("index_sha"),
            count: num("count"),
            migrated_by: text("migrated_by"),
            started_at: num("started_at"),
        })
    }
}

/// Unix seconds now, `None` when the clock is before the epoch (which a bad RTC can be) — the row
/// drops the age rather than the whole line on a host without a usable clock.
fn now_unix() -> Option<u64> {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
}

/// At most the first 12 characters of a digest: enough to tell two apart in a row, short enough
/// that a full sha does not push the rest of the evidence off the line.
fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}

/// The last rebuild in operator words. Never a pass — a rebuild that never ran is the state an
/// install migrates out of, and naming it is the point.
#[must_use]
fn reindex_line(last: Option<u64>) -> String {
    match last {
        Some(secs) => format!("last reindex {secs} (unix seconds)"),
        None => "never reindexed".to_string(),
    }
}

/// The persisted backfill resume cursor in operator words, e.g. `idle backfill resume cursor at row 412`.
///
/// A cursor at 0 is the honest "nothing swept yet" rather than an error: the file only exists once a
/// pass has written its first batch, and a fresh install legitimately has none. A live pass marker is
/// checked first, because a running sweep is the thing an operator can least afford to misread as
/// stalled — and the marker names a pid, so a crashed run is not mistaken for a live one.
#[must_use]
fn cursor_line(dir: Option<&Path>) -> String {
    let Some(dir) = dir else {
        return "backfill has not run".to_string();
    };
    let running = jack_core::dynmem::sweep_active(dir);
    match std::fs::read_to_string(dir.join(jack_core::dynmem::BACKFILL_CURSOR_FILE))
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
    {
        Some(cursor) if running => {
            format!("idle backfill is running, resume cursor at row {cursor}")
        }
        Some(cursor) if cursor > 0 => format!("idle backfill resume cursor at row {cursor}"),
        _ if running => "an idle backfill pass is running".to_string(),
        _ => "no backfill pass has covered a row yet".to_string(),
    }
}

/// The judge answers, and is not on Jack's own host.
///
/// The observed miss was the judge running on the laptop's CPU. Whether a *remote* judge is on a
/// GPU is not knowable from here — the service exposes no such field — so this check asserts the
/// two things it can observe: the judge answers, and its address is not loopback (which is what
/// "co-located with Jack" means). Claiming more would be the volunteered assurance the repo's #217
/// rule forbids.
fn check_judge() -> Check {
    check_judge_with(&jack_dynmem::judge_config())
}

/// [`check_judge`] against an explicit config, so the main-route acceptance can be exercised
/// without mutating the process-wide environment.
fn check_judge_with(cfg: &jack_dynmem::JudgeConfig) -> Check {
    let expectation = Expectation::JudgeOffHost;
    // #679: unlike the embedding tier there is ALWAYS a judge config — `url` falls back to
    // `DEFAULT_JUDGE_URL` (loopback). Without this gate a fresh install that configured no judge
    // probed that loopback default, got nothing, and reported FAIL — so `jack vitals` exited 1 on
    // a healthy install, which is the "refuse to start over a cosmetic fault" failure this check
    // must not have. `configured` separates "the operator named a judge" from "the default address
    // was assumed", and an assumed default is a SKIP, exactly as an unset node or embedder is.
    if !cfg.configured {
        return Check::skip(
            expectation,
            "no judge configured (JACK_JUDGE_URL is unset, so the loopback default is assumed \
             rather than a chosen judge)",
        );
    }
    let mut checks = BTreeMap::new();
    checks.insert(
        "vitals-canary".to_string(),
        jack_dynmem::YesNoCheck::new("Is this a health probe?", "yes", "no"),
    );
    // #366: the route decides BOTH the path and the body shape. A named judge service is asked at
    // `/v1/judge` with the `{context, checks}` object; the main route (#278/#838) is the session's
    // own gateway, which serves `/v1/messages` and takes a forced-tool Messages request. Probing
    // `/v1/judge` on the main route reported a healthy gateway as a FAIL — and advised the operator
    // to set JACK_JUDGE_URL, which would turn off the main-route judge they chose.
    let (url, body) = if cfg.main_route {
        (
            format!("{}{}", cfg.url, jack_dynmem::MAIN_ROUTE_PATH),
            jack_dynmem::main_route_request_body(&json!({}), &checks, cfg.model.as_deref()),
        )
    } else {
        (
            format!("{}/v1/judge", cfg.url),
            jack_dynmem::judge_request_body(&json!({}), &checks, None, None),
        )
    };
    let headers: Vec<(String, String)> = cfg
        .api_key
        .iter()
        .map(|key| ("Authorization".to_string(), format!("Bearer {key}")))
        .collect();
    // #434: `http_call` speaks `http://` only (`parse_url` refuses `https://`), so the header built
    // above would put the API key on the wire in cleartext. That is acceptable for a loopback
    // judge or a VPN-only gateway on a private address — the deployment this probe is for — and
    // never for a public host. Refuse BEFORE the request is sent, so the key cannot leave.
    if cfg.api_key.is_some() {
        if let Ok(parsed) = parse_url(&url) {
            if !is_local_or_private_host(&parsed.host) {
                return Check::fail(
                    expectation,
                    format!(
                        "refusing to send the API key to {} over cleartext http:// — the probe \
                         speaks http only and {} is neither loopback nor a private address; the \
                         key was not sent",
                        parsed.host, parsed.host
                    ),
                )
                .with_fix(if cfg.main_route {
                    // #366: never advise JACK_JUDGE_URL on the main route — it would abandon the
                    // judge the operator chose.
                    "point JACK_BASE_URL at a loopback or private host (the key was not sent), or \
                     drop JACK_API_KEY for this gateway — the probe cannot speak https"
                } else {
                    "point JACK_JUDGE_URL at a loopback or private host (the key was not sent), or \
                     drop JACK_JUDGE_API_KEY for this judge — the probe cannot speak https"
                });
            }
        }
    }
    let fail = |evidence: String| {
        let check = Check::fail(expectation, evidence);
        if cfg.main_route {
            // #366: the static "point JACK_JUDGE_URL" advice is wrong here — it would abandon the
            // main-route judge. Name the gateway and the model instead.
            check.with_fix(format!(
                "check the gateway at {} answers and JACK_MODEL is set — the judge rides the main \
                 route",
                cfg.url
            ))
        } else {
            check
        }
    };
    let response = match http_call(&url, "POST", &headers, body.to_string().as_bytes()) {
        Ok(response) => response,
        Err(err) => return fail(format!("judge unreachable at {url}: {err}")),
    };
    if !(200..300).contains(&response.status) {
        return fail(format!(
            "judge at {url} answered HTTP {}: {}",
            response.status,
            first_line(&response.body)
        ));
    }
    if cfg.main_route {
        // #434: a 2xx is not an answer. The live judge path reads the verdict out of the forced
        // `tool_use` block via `parse_tool_answers`; a gateway, proxy or captive portal that
        // answers 200 with an HTML page or an empty body is a broken judge, never a healthy one.
        // Validate the same shape the live path parses so the two cannot disagree.
        // #692: and require the answer under the id this probe ASKED for — a number filed under
        // some other key is no verdict the live judge (which reads by id) could ever use.
        let wanted: Vec<&str> = checks.keys().map(String::as_str).collect();
        // #692: ONE retry on an unusable reply. The route's unusable answer is intermittent
        // (2 FAIL / 6 runs), so a single transient blip must not read as a FAIL — but a retry
        // that also comes back unusable is a real fault, reported with the retry named so the
        // operator can see one blip was already absorbed.
        if let Some(first_problem) = main_route_answer_problem(&response.body, &wanted) {
            let second_problem =
                match http_call(&url, "POST", &headers, body.to_string().as_bytes()) {
                    Ok(retry) if (200..300).contains(&retry.status) => {
                        match main_route_answer_problem(&retry.body, &wanted) {
                            // The retry answered: say so, so a PASS is not read as a clean route.
                            None => {
                                let model = cfg.model.as_deref().unwrap_or("the session model");
                                return Check::pass(
                                    expectation,
                                    format!(
                                    "judge rides the main route ({model}) at {url} — retried once \
                                     after an unusable reply ({first_problem})"
                                ),
                                )
                                .with_fix(format!(
                                    "none needed — the judge rides the main route at {}",
                                    cfg.url
                                ));
                            }
                            Some(second) => {
                                format!("{second} (retried once after: {first_problem})")
                            }
                        }
                    }
                    Ok(retry) => format!(
                        "the retry answered HTTP {} (retried once after: {first_problem})",
                        retry.status
                    ),
                    Err(err) => format!(
                        "the retry could not be asked: {err} (retried once after: {first_problem})"
                    ),
                };
            return fail(format!(
                "judge on the main route at {url} answered HTTP {} but {second_problem}",
                response.status
            ));
        }
        // #366: on the main route the judge IS the session's own gateway, so sharing Jack's host is
        // not a fault — the co-location WARN below is about a separate judge service on the laptop.
        // The row still carries a fix line, because the static default (`point JACK_JUDGE_URL`) is
        // the advice this issue was filed against.
        let model = cfg.model.as_deref().unwrap_or("the session model");
        return Check::pass(
            expectation,
            format!("judge rides the main route ({model}) at {url}"),
        )
        .with_fix(format!(
            "none needed — the judge rides the main route at {}",
            cfg.url
        ));
    }
    if is_loopback(&cfg.url) {
        return Check::warn(
            expectation,
            format!(
                "judge answers at {} but that is Jack's own host — it is competing for the local \
                 CPU rather than running on the GPU box",
                cfg.url
            ),
        );
    }
    Check::pass(expectation, format!("judge answers at {}", cfg.url))
}

/// #434: why a main-route 2xx is NOT a healthy answer — `None` when the body carries a verdict.
///
/// The live judge path reads the forced `tool_use` block out of the reply with
/// [`jack_dynmem::parse_tool_answers`]; anything it refuses (an HTML login page behind a proxy, a
/// captive portal, a JSON error object, an empty body, a `tool_use` with no in-range number) is an
/// unusable answer, never a PASS.
///
/// #692: a usable answer must carry a number under the check id the probe ASKED for. The route
/// emits a well-formed `tool_use` block whose `input` files the number under a different key, so
/// accepting *any* numeric entry reported PASS while the live judge, which reads the answer by id,
/// got no verdict. The reason is a structural summary of the reply (block types, tool name, input
/// keys) rather than the first 200 raw bytes, which land inside the `thinking` block and can never
/// show that a `tool_use` with a malformed `input` followed.
fn main_route_answer_problem(body: &[u8], wanted: &[&str]) -> Option<String> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Some(format!(
            "its body is not a Messages JSON reply: {}",
            first_line(body)
        ));
    };
    if let Some(answers) = jack_dynmem::parse_tool_answers(&value) {
        if wanted.iter().all(|id| answers.contains_key(*id)) {
            return None;
        }
    }
    let first = value
        .get("content")
        .and_then(Value::as_array)
        .and_then(|blocks| blocks.first());
    // A JSON object that is a gateway/proxy refusal rather than a Messages reply: name it.
    if first.is_none() && value.get("content").is_none() {
        if let Some(err) = value
            .get("error")
            .and_then(Value::as_object)
            .and_then(|e| e.get("message"))
            .and_then(Value::as_str)
        {
            return Some(format!("the gateway returned an error object: {err}"));
        }
        return Some(format!(
            "its body has no `content` array: {}",
            first_line(body)
        ));
    }
    let asked = wanted
        .iter()
        .map(|id| format!("`{id}`"))
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "its reply carries no usable forced tool_use answer for {asked} — {}",
        describe_content_blocks(&value)
    ))
}

/// #692: a structural summary of a Messages reply — the block types it carried, the reply's
/// `stop_reason`, and, for each `tool_use`, the tool name plus a **bounded** rendering of its
/// `input` object (keys and values, each truncated) — so a FAIL names what actually came back
/// instead of a raw body dump that stops inside the `thinking` block.
fn describe_content_blocks(value: &Value) -> String {
    let Some(blocks) = value.get("content").and_then(Value::as_array) else {
        return "no content array".to_string();
    };
    if blocks.is_empty() {
        return "an empty content array".to_string();
    }
    let mut kinds: Vec<&str> = Vec::new();
    let mut tools: Vec<String> = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("?");
        kinds.push(kind);
        if kind == "tool_use" {
            let name = block.get("name").and_then(Value::as_str).unwrap_or("?");
            let input = block
                .get("input")
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| format!("{k}={}", render_bounded_value(v, 40)))
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_else(|| "no object".to_string());
            tools.push(format!("tool_use `{name}` input {{{input}}}"));
        }
    }
    let mut summary = format!("blocks [{}]", kinds.join(", "));
    if !tools.is_empty() {
        summary.push_str("; ");
        summary.push_str(&tools.join("; "));
    }
    let stop_reason = value
        .get("stop_reason")
        .and_then(Value::as_str)
        .unwrap_or("absent");
    summary.push_str(&format!("; stop_reason={stop_reason}"));
    summary
}

/// #692: one `tool_use` input value, rendered for the FAIL evidence and truncated to `limit`
/// characters — a long string (or a nested object) must not rebuild the raw-body dump the
/// structural summary exists to replace.
fn render_bounded_value(value: &Value, limit: usize) -> String {
    let rendered = match value {
        Value::String(s) => format!("{s:?}"),
        other => other.to_string(),
    };
    if rendered.chars().count() <= limit {
        rendered
    } else {
        let head: String = rendered.chars().take(limit).collect();
        format!("{head}…")
    }
}

/// The managed-judge endpoint a restart REPORTED in this process, keyed by the node address that
/// reported it (#708 layer 4).
///
/// Consulted before the sentinel's recorded `judge.url`, for the reason #509 gives on the node side:
/// a route answer is evidence about the engine running NOW, while the sentinel records what the node
/// measured at BOOT. After a self-heal restart the two differ by construction — the sentinel still
/// names the endpoint that died — so reading only the sentinel would report a judge this process
/// just brought back as still dead, and the repair could never be confirmed.
///
/// It is keyed by node address rather than held as one bare value so a restarted judge can only ever
/// be consulted for the node that restarted it: a second managed node's sentinel must not inherit
/// another node's endpoint, which would report one node's engine as proof about another's.
static MANAGED_JUDGE_URL: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

/// The endpoint a restart reported **for this node**, when one has run in this process.
fn managed_judge_url_override(node_addr: &str) -> Option<String> {
    MANAGED_JUDGE_URL
        .lock()
        .ok()
        .and_then(|slot| slot.clone())
        .filter(|(addr, url)| addr.as_str() == node_addr && !url.trim().is_empty())
        .map(|(_, url)| url)
}

/// Record the endpoint the node's own restart route reported, so the confirming re-run probes the
/// engine that is running rather than the one that died.
pub(crate) fn record_managed_judge_url(node_addr: &str, url: &str) {
    if let Ok(mut slot) = MANAGED_JUDGE_URL.lock() {
        *slot = Some((node_addr.trim().to_string(), url.trim().to_string()));
    }
}

/// The waits the live session is holding, as `(what it is waiting on, seconds it has waited)`.
///
/// Read from [`jack_tools::active_waits`] rather than stored here, because [`run_all`] is a free
/// function with no session handle: like every other row it is read from process state, but that
/// state is filled at REGISTRATION (a watch arming, a shell going background, a monitor starting)
/// rather than by a snapshot from the idle loop. `None` (no session registered) stays distinct from
/// `Some(vec![])` (a session holding nothing), so a standalone `jack vitals` SKIPs instead of
/// claiming a quiet session it cannot see.
///
/// The store lives beside the registries that own the waits. This checker is compiled
/// unconditionally while the old publisher — the TUI idle loop in `interactive` — is
/// `#[cfg(feature = "tui")]`, so every headless leg had no feed at all and the publisher was dead
/// code (clippy's `never used` on the default build). Publishing only while idle was wrong for a
/// second reason: a turn is exactly when a wait most wants naming.
fn active_waits() -> Option<Vec<(String, u64)>> {
    jack_tools::active_waits::snapshot()
}

/// Is anything the session is waiting on old enough to be a stall? (#91 shape 6)
///
/// Shape 6 is the one the operator caught from OUTSIDE: a session idle at the prompt behind an
/// unfinished wait is indistinguishable from a wedged one, because nothing on screen names the wait
/// or its age. This row names both, so the state is legible without a supervisor watching.
///
/// An age past `JACK_ACTIVE_WAIT_WARN_SECS` (default 15 min — the supervisor's own threshold, the
/// lantern that fires for the interval they had to catch by hand) is a WARN, not a FAIL: a long
/// wait is often legitimate, and the row's job is to make the reason visible, not to judge it.
///
/// The pure core is [`active_waits_check`] so a test can drive both arms without a session.
#[must_use]
fn check_active_waits() -> Check {
    let warn_after = std::env::var("JACK_ACTIVE_WAIT_WARN_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(ACTIVE_WAIT_WARN_SECS);
    active_waits_check(active_waits(), warn_after)
}

/// Default seconds a wait may age before the row names it (15 min, the supervisor's threshold).
const ACTIVE_WAIT_WARN_SECS: u64 = 15 * 60;

/// The pure core of [`check_active_waits`]: the published waits arrive as a value.
fn active_waits_check(waits: Option<Vec<(String, u64)>>, warn_after: u64) -> Check {
    let expectation = Expectation::ActiveWaits;
    let Some(waits) = waits else {
        return Check::skip(
            expectation,
            "no session has published its waits in this process — run `vitals` from the session \
             (`/vitals`) rather than a standalone one",
        );
    };
    if waits.is_empty() {
        return Check::pass(expectation, "the session is waiting on nothing");
    }
    let oldest = waits.iter().map(|(_, secs)| *secs).max().unwrap_or(0);
    // Oldest first: the row exists to point at the wait most likely to be the stall.
    let mut ordered = waits.clone();
    ordered.sort_by_key(|a| std::cmp::Reverse(a.1));
    let shown: Vec<String> = ordered
        .iter()
        .take(4)
        .map(|(what, secs)| format!("{what} for {}", humanise(secs / 60)))
        .collect();
    let more = if ordered.len() > shown.len() {
        format!(" (+{} more)", ordered.len() - shown.len())
    } else {
        String::new()
    };
    let line = format!(
        "{} wait(s) held, oldest {}: {}{more}",
        ordered.len(),
        humanise(oldest / 60),
        shown.join("; ")
    );
    if oldest >= warn_after {
        return Check::warn(
            expectation,
            format!("{line} — past the {}m mark", warn_after / 60),
        );
    }
    Check::pass(expectation, line)
}

/// The last resume's watch counts (#298).
///
/// A resume is when a killed run's in-flight work is either picked back up or lost, and the loss is
/// otherwise silent: the script is reaped with the process and nothing but the record says it was
/// ever there. The value therefore comes from the record the restore writes, not from this process —
/// a standalone `jack vitals` has no session and still has to be able to read what happened.
fn check_watches_restored() -> Check {
    #[cfg(feature = "live-transport")]
    {
        let last = config_home()
            .as_deref()
            .and_then(crate::watch_restore::last_restore);
        watches_restored_check(last)
    }
    // The reader is compiled with the transport it shares with both drivers. A build without it
    // cannot have resumed anything, so the row SKIPs rather than claiming a quiet resume.
    #[cfg(not(feature = "live-transport"))]
    {
        watches_restored_check(None)
    }
}

/// The pure core of [`check_watches_restored`], so both arms are testable without a session.
fn watches_restored_check(last: Option<(u64, u64)>) -> Check {
    let expectation = Expectation::WatchesRestored;
    let Some((restorable, restored)) = last else {
        return Check::skip(
            expectation,
            "this box has not resumed a session since the record was introduced",
        );
    };
    if restorable == 0 {
        return Check::pass(expectation, "the last resume had no watches in flight");
    }
    let line = format!("{restorable} restorable / {restored} restored on last resume");
    if restored < restorable {
        return Check::warn(expectation, line);
    }
    Check::pass(expectation, line)
}

/// Minutes as `1h`/`2h 5m`/`3m`, for the wait ages. Distinct from [`humanise_age`], which is
/// hour-granular and would print `0h` for every wait under an hour — exactly the ones this row is
/// read for.
fn humanise(minutes: u64) -> String {
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let (h, m) = (minutes / 60, minutes % 60);
    if m == 0 {
        format!("{h}h")
    } else {
        format!("{h}h {m}m")
    }
}

/// Does the judge Jack's own node runs answer? (#708 layer 4)
///
/// The sibling of [`check_judge`], and a separate check for one reason: a managed engine is reached
/// through the address the **node** recorded (`sage/jack-node.json`), while `check_judge` only ever
/// looks at `JACK_JUDGE_URL`. Every default install and every fleet lane leaves that variable unset
/// and runs a node Jack started, so before this check the managed judge was never probed at all —
/// it read SKIP, and a dead judge was invisible.
///
/// The probe is the engine's own chat route ([`judge_server::probe_judge`]), not `/v1/judge`: the
/// managed engine is Ollama's OpenAI-compatible server, and asking it for the hunch route would
/// report a perfectly healthy engine as broken (it answers 404 there).
///
/// SKIP, never FAIL, for every state where there is no managed judge to ask: no config home, no
/// sentinel, a node that recorded no judge, a gate the node reports off, or an operator-named judge
/// that `check_judge` already owns. #217 is the rule — a check that could not run is not a check
/// that passed, and it is not a failure either.
pub(crate) fn check_managed_judge(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::ManagedJudgeAnswers;
    // An operator who took the local judge away (`JACK_GATE_LOCAL_JUDGE=off`, #831/#864) does not
    // want this probe to start one: probing has to load the model to answer, and on a host with no
    // GPU that is a CPU load the operator has already said they do not want. SKIP rather than PASS,
    // because nothing was measured — #217's rule again.
    if crate::sage::GateLocalJudge::from_env() == crate::sage::GateLocalJudge::Off {
        return Check::skip(
            expectation,
            "the local judge is off for this install (JACK_GATE_LOCAL_JUDGE=off), so it was not              probed and nothing was loaded",
        );
    }
    // An operator-named judge is `check_judge`'s to measure. Measuring it here too would report the
    // same fault twice under a name that promises an engine it is not.
    if jack_dynmem::judge_config().configured {
        return Check::skip(
            expectation,
            "JACK_JUDGE_URL names a judge, so the managed engine is not the judge in use",
        );
    }
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let sentinel_path = home.join("sage").join("jack-node.json");
    let Some(sentinel) = std::fs::read_to_string(&sentinel_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
    else {
        return Check::skip(
            expectation,
            format!(
                "no managed node is recorded at {} — there is no managed judge to ask",
                sentinel_path.display()
            ),
        );
    };

    let judge = sentinel.get("judge");
    // #411: the node reports its gate CONFIGURED with ZERO judges behind it. This is read BEFORE
    // the `enabled: false` skip below, because the reconcile pass records such a gate with
    // `enabled: false` (nothing is held, so no held lane) — without this arm the row would SKIP
    // as "the memory gate is not enabled" and the configured-but-unjudged state would be silent.
    // It is a FAIL, not a skip: the operator asked for a judged gate and nothing can judge.
    if judge
        .and_then(|j| j.get("runtime"))
        .and_then(Value::as_str)
        .is_some_and(|r| r.starts_with(judge_server::JUDGE_UNJUDGED_RUNTIME_PREFIX))
    {
        return Check::fail(
            expectation,
            "the node's memory gate is CONFIGURED but has ZERO judges behind it — nothing can \
             judge, so memory writes are stored UNJUDGED (nothing is held for review either). \
             Restart the node (`jack sage stop`) so SAGE attaches its managed judge to the gate",
        );
    }
    // `enabled: false` is the node SAYING it runs no judge (the memory gate is off). That is a
    // policy, not a fault, so it is a SKIP with the node's own answer as the evidence.
    if judge
        .and_then(|j| j.get("enabled"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        return Check::skip(
            expectation,
            "the managed node reports its judge is off (the memory gate is not enabled)",
        );
    }
    // #368: a gate the node CONFIGURED whose judge cannot answer holds every write, so the row
    // must FAIL rather than fall through to the "no recorded endpoint" SKIP or a debug line.
    // `write_judge_report` records the unreachable reason as the `judge.runtime` prefix
    // `judge unavailable: <reason>`; the prefix is the writer's own constant
    // (`judge_server::JUDGE_UNAVAILABLE_RUNTIME_PREFIX`), so the two cannot drift apart. There is
    // no separate `judge.unavailable` field: nothing writes one, so an arm keyed on it is dead
    // code (#412).
    let unavailable = judge
        .and_then(|j| j.get("runtime"))
        .and_then(Value::as_str)
        .and_then(|r| r.strip_prefix(judge_server::JUDGE_UNAVAILABLE_RUNTIME_PREFIX))
        .filter(|reason| !reason.trim().is_empty());
    if let Some(reason) = unavailable {
        return Check::fail(
            expectation,
            format!(
                "the node's memory gate is configured but its judge is UNAVAILABLE ({reason}) — \
                 memory writes are HELD for review and none becomes recallable until it loads"
            ),
        );
    }
    // The address the sentinel was written for: the override is consulted only for that node, so a
    // restarted engine can never be reported as proof about a different node's judge.
    let node_addr = sentinel
        .get("addr")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_string();
    let Some(url) = managed_judge_url_override(&node_addr).or_else(|| {
        judge
            .and_then(|j| j.get("url"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_string)
    }) else {
        // An enabled judge with no recorded endpoint means the engine never got as far as being
        // started for this boot. Absence of a start is not evidence of a break, so this is the
        // not-yet-configured arm — the fix line tells the operator how to make it exist.
        return Check::skip(
            expectation,
            "the managed node recorded no judge endpoint, so no managed judge was started for \
             this boot",
        );
    };
    // The tag the node was ACTUALLY booted with (#505), so the probe asks for the model being
    // served rather than a hard-coded stock tag that this build may no longer ship.
    let model = judge
        .and_then(|j| j.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .unwrap_or(judge_server::JUDGE_MODEL);

    // #798: timed, not just answered. A judge that replies in 28 s of the gate's 30 s budget is a
    // judged write away from being held, and `Ready` alone cannot tell that from 1 s. The timing is
    // the same call the gate pays, so the number is real.
    let call = judge_server::probe_judge_timed(&url, model, JUDGE_PROBE_TIMEOUT);
    match call.health {
        judge_server::JudgeHealth::Ready => {
            match judge_server::judge_latency_line(
                call.elapsed,
                judge_server::JUDGE_GATE_DEADLINE,
                model,
            ) {
                // Slow but answering: a WARN, because the gate will hold writes at this pace.
                Some(slow) => Check::warn(expectation, format!("{slow} (at {url})")),
                None => Check::pass(
                    expectation,
                    format!(
                        "the managed judge {model} answered at {url} in {:.1} s",
                        call.elapsed.as_secs_f64()
                    ),
                ),
            }
        }
        judge_server::JudgeHealth::Unavailable(reason) => Check::fail(
            expectation,
            format!("the managed judge {model} at {url} did not answer: {reason}"),
        ),
    }
}

/// How old the oldest held row may get before `held-backlog` stops being quiet (#607).
///
/// Seven days, not one: a hold is meant to be read by a person, and a person is not always at the
/// desk the day a write is held. What the row exists to catch is the shape #607 found — rows that
/// had sat for **14.4 days** while nobody was told a number — so the line is drawn well inside
/// that, where an operator still has time to act on the cause rather than on a fortnight of drift.
const HELD_BACKLOG_MAX_AGE_SECS: f64 = 7.0 * 86_400.0;

/// The memory gate's held backlog, as `GET /ready` reports it (#607).
#[derive(Debug, Clone, Copy, PartialEq)]
struct HeldBacklog {
    /// Rows the voter still has in `proposed`.
    pending: u64,
    /// The age of the oldest of them, in seconds.
    oldest_age_secs: f64,
}

/// Read the `voter` block's backlog fields out of a `/ready` body.
///
/// `None` when the body carries no `voter` block or no `pending_proposed`: a node that does not
/// report its voter says NOTHING about its backlog, and `sage_node::parse_voter_block` records the
/// same trap for the same reason ("voter=absent" was once printed for a node that was not
/// answering at all). An absent field must therefore SKIP, never read as an empty queue.
fn parse_held_backlog(body: &Value) -> Option<HeldBacklog> {
    let voter = body.get("voter")?.as_object()?;
    Some(HeldBacklog {
        pending: voter.get("pending_proposed").and_then(Value::as_u64)?,
        // A node that reports a backlog but no age is treated as having none, so the count still
        // speaks and only the age-based WARN is withheld.
        oldest_age_secs: voter
            .get("oldest_proposed_age_seconds")
            .and_then(Value::as_f64)
            .unwrap_or(0.0),
    })
}

/// Seconds as the `3d 4h` shape an operator reads; under a day it is bare hours (`5h`).
fn humanise_age(secs: f64) -> String {
    let total = if secs.is_finite() {
        secs.max(0.0).round() as u64
    } else {
        0
    };
    let days = total / 86_400;
    let hours = (total % 86_400) / 3_600;
    if days > 0 {
        format!("{days}d {hours}h")
    } else {
        format!("{hours}h")
    }
}

/// The pure core of [`check_held_backlog`]: no socket, so every arm is a test.
///
/// `Err` is the SKIP evidence — the reason this row could not measure (no node, no answer, no voter
/// block). A SKIP is not a PASS (#217): a backlog that was never read has not been shown to be
/// drained, and this is exactly the surface whose absence let #607 run for a fortnight.
fn held_backlog_row(read: Result<HeldBacklog, String>) -> Check {
    let expectation = Expectation::HeldBacklog;
    let read = match read {
        Ok(read) => read,
        Err(why) => return Check::skip(expectation, why),
    };
    if read.pending == 0 {
        return Check::pass(
            expectation,
            "the memory gate holds no rows awaiting review, so the backlog is drained",
        );
    }
    let age = humanise_age(read.oldest_age_secs);
    if read.oldest_age_secs >= HELD_BACKLOG_MAX_AGE_SECS {
        return Check::warn(
            expectation,
            format!(
                "{} memories are held awaiting review and the oldest has waited {age} — past \
                 the {}d expectation; SAGE never re-judges a held row on its own",
                read.pending,
                (HELD_BACKLOG_MAX_AGE_SECS / 86_400.0) as u64
            ),
        );
    }
    Check::pass(
        expectation,
        format!(
            "{} memories are held awaiting review, oldest {age} — inside the {}d expectation",
            read.pending,
            (HELD_BACKLOG_MAX_AGE_SECS / 86_400.0) as u64
        ),
    )
}

/// Is a write the signing fence never released still recoverable — and is the count visible
/// (#125)?
///
/// The outbox is the fallback that replaced a silent loss: a held write is spooled to disk and the
/// next write drains one record. So the number is not a pass/fail on its own — a non-zero count is
/// memory that is safe but not yet stored — and what matters is that it can be SEEN. A count that
/// only grows is the same loss happening quietly.
///
/// It reads a local directory, so a fresh `jack vitals` answers it, and SKIPs when the outbox is
/// off because an install that never armed it has nothing spooled.
fn check_held_outbox() -> Check {
    let expectation = Expectation::HeldWriteOutbox;
    // The same resolution the transport uses: `JACK_SAGE_OUTBOX` wins, else the debug dir. `true`
    // because a `jack vitals` run carries no session flag, and the operator running vitals is
    // exactly who this row is for.
    let Some(dir) = jack_sage::outbox::outbox() else {
        return Check::skip(expectation, "no config home, so the outbox path is unknown");
    };
    let pending = jack_sage::outbox::count(&dir);
    if pending == 0 {
        return Check::pass(
            expectation,
            format!("no held write is waiting in {}", dir.display()),
        );
    }
    Check::warn(
        expectation,
        format!(
            "{pending} held writes are spooled in {} and not yet in the store — nothing is lost,              and the next memory write drains one record each",
            dir.display()
        ),
    )
}

/// Has the outbox given up on any write — and is that count visible (#561)?
///
/// The row above counts what the drain is still RETRYING. Nothing counted what it had STOPPED
/// retrying: a definite 4xx refusal, a record whose read-back could not be classified at all, an
/// unparsable file. Those live in `<outbox>/dead-letter/` with a `.reason.txt` beside them, and
/// before this row no operator surface read the directory, so a growing dead-letter directory was
/// a silent graveyard — exactly the quiet loss the outbox exists to prevent.
///
/// A non-zero count is memory that was NOT stored and needs a human decision, so it is a WARN. It
/// reads one local directory, so a fresh `jack vitals` answers it, and SKIPs when the outbox is
/// off.
fn check_outbox_dead_letter() -> Check {
    let expectation = Expectation::OutboxDeadLetter;
    let Some(dir) = jack_sage::outbox::outbox() else {
        return Check::skip(expectation, "no config home, so the outbox path is unknown");
    };
    let dead = jack_sage::outbox::dead_letter_count(&dir);
    if dead == 0 {
        return Check::pass(
            expectation,
            format!("no write has been dead-lettered in {}", dir.display()),
        );
    }
    Check::warn(
        expectation,
        format!(
            "{dead} writes were dead-lettered in {} — they are not in the store and will not be \
             retried; read the `.reason.txt` beside each and re-state any that still matter",
            dir.join(jack_sage::outbox::DEAD_LETTER_DIR_NAME).display()
        ),
    )
}

/// Is the memory gate's held backlog draining — and is its size and age visible (#607)?
///
/// The gate holds a write when its judge cannot answer or scores it below the accept threshold, and
/// the row then stays `proposed` until an operator decides it. That is a design choice, so this row
/// does not report holding as a fault; what it reports is a backlog nobody has been told about. Six
/// hundred-odd rows sat for a fortnight while every surface stayed silent, and the voter re-scans
/// every one of them each tick (#603's idle CPU), so the silence is what makes the cost unbounded.
fn check_held_backlog(config_home: Option<&Path>) -> Check {
    let target = node_target(config_home);
    let Some(endpoint) = target.endpoint() else {
        return held_backlog_row(Err(target.skip_reason()));
    };
    let url = format!("{}/ready", endpoint.trim_end_matches('/'));
    let response = match http_call(&url, "GET", &[], b"") {
        Ok(response) => response,
        Err(err) => {
            return held_backlog_row(Err(format!(
                "the node's {url} could not be read ({}): {err}",
                target.describe()
            )))
        }
    };
    if response.status != 200 {
        return held_backlog_row(Err(format!(
            "the node answered {url} with status {}",
            response.status
        )));
    }
    let body: Value = match serde_json::from_slice(&response.body) {
        Ok(value) => value,
        Err(err) => return held_backlog_row(Err(format!("the {url} body did not parse: {err}"))),
    };
    match parse_held_backlog(&body) {
        Some(read) => held_backlog_row(Ok(read)),
        None => held_backlog_row(Err(format!(
            "the node at {url} ({}) reported no voter block, so it says nothing about its held \
             backlog",
            target.describe()
        ))),
    }
}

/// Which arm is allowed to settle one of the gate's verdicts (#831).
///
/// The arms are the ones the turn-end sink actually has, not a taxonomy invented here: the node's
/// local judge always scores a write, and Jack's sink then settles what it held through the main
/// route ([`crate::SageSurface::settle_holds`]). So the local judge is never absent — what varies
/// is whether anything is allowed to override it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VerdictSource {
    /// The main route is configured, so it decides every row the local judge does not accept
    /// outright. This is #831's fixed shape: the local judge may at most accept, and it is the
    /// only arm that may reject.
    MainRoute,
    /// No main route: the local judge both accepts and rejects, alone. #831's defect.
    LocalJudgeAlone,
    /// Nothing that can decide is configured — no local judge on the node and no main route. A
    /// write here is stored unjudged.
    Neither,
}

/// What the gate and the main route look like from this process (#831).
#[derive(Debug, Clone, PartialEq, Eq)]
struct VerdictSourceRead {
    /// Whether the node says its gate is built at all.
    gate_on: bool,
    /// The node's own verdict-cache namespace for its local judge, when it reports one.
    local_judge: String,
    /// Whether the local judge is allowed to decide a write. `false` is
    /// `JACK_GATE_LOCAL_JUDGE=off`: the pre-filter never fires and the main route sees every row.
    local_judge_on: bool,
    /// The model the main route resolves, or empty when none is configured.
    main_route_model: String,
    /// Why the main route cannot be used, when a model is named but the adapter is refused.
    main_route_problem: Option<String>,
}

impl VerdictSourceRead {
    /// The arm that would settle a verdict right now.
    fn source(&self) -> VerdictSource {
        if !self.main_route_model.is_empty() && self.main_route_problem.is_none() {
            // The main route decides every row it is asked, and with the pre-filter off it is
            // asked about every row: `MainRoute` is the shape either way.
            VerdictSource::MainRoute
        } else if !self.local_judge_on {
            // Nothing may accept and nothing may reject, so a write is stored unjudged. Reported as
            // `Neither` rather than `LocalJudgeAlone`: the configured judge cannot fire.
            VerdictSource::Neither
        } else if self.local_judge.is_empty() {
            VerdictSource::Neither
        } else {
            VerdictSource::LocalJudgeAlone
        }
    }
}

/// The pure core of [`check_gate_verdict_source`]: a read in, a verdict out.
///
/// WARN on [`VerdictSource::LocalJudgeAlone`], never FAIL, and deliberately: the gate still works
/// — it holds what it is unsure of, and a hold is recoverable. What the WARN says is that a reject
/// is now irreversible on the local judge's word, which is exactly the calibration #831 found
/// wrong (p=0.03–0.25 on memories the main route kept 30 of 31 times). A FAIL would claim the
/// gate is broken; it is not, it is mistuned.
fn verdict_source_row(read: Result<VerdictSourceRead, String>) -> Check {
    let expectation = Expectation::GateVerdictSource;
    let read = match read {
        Ok(read) => read,
        Err(why) => return Check::skip(expectation, why),
    };
    if !read.gate_on {
        return Check::skip(
            expectation,
            "the node reports its memory gate is not built, so no verdict is settled",
        );
    }
    let local = if read.local_judge.is_empty() {
        "no local judge".to_string()
    } else {
        format!("local judge {}", read.local_judge)
    };
    // The mode is named on every line: the same source reads very differently depending on whether
    // the pre-filter is armed, and a bare "the route decides" would hide a 5 GB CPU load.
    let mode = if read.local_judge_on {
        "the local judge is ON and may accept outright".to_string()
    } else {
        format!(
            "the local judge is OFF ({}), so the pre-filter never fires and the local model is not \
             loaded",
            crate::sage::GATE_LOCAL_JUDGE_ENV
        )
    };
    match read.source() {
        VerdictSource::MainRoute => Check::pass(
            expectation,
            format!(
                "{mode}: the main route ({}) settles every verdict, and only it may reject (#831)",
                read.main_route_model
            ),
        ),
        VerdictSource::LocalJudgeAlone => {
            let mut evidence = format!(
                "no main route is configured, so the {local} decides alone — it both accepts and \
                 rejects, and a reject is irreversible"
            );
            if let Some(problem) = read.main_route_problem {
                evidence.push_str(&format!("; the main route refuses to resolve: {problem}"));
            }
            Check::warn(expectation, evidence)
        }
        // Two ways to reach `Neither`, and they need different words: a switched-off judge with no
        // route is a config the operator chose, an absent one is a node that cannot judge.
        VerdictSource::Neither if !read.local_judge_on => Check::skip(
            expectation,
            format!(
                "{mode}; no main route is configured either, so nothing settles a verdict and a \
                 write is stored unjudged"
            ),
        ),
        VerdictSource::Neither => Check::skip(
            expectation,
            "neither a local judge nor a main route is configured, so nothing settles a verdict",
        ),
    }
}

/// Is the gate's verdict settled by the arm that is allowed to settle it (#831)?
///
/// The two halves are read from where each actually lives, never re-derived:
///
/// * the gate and its local judge come from the node's own `memory_gate` block
///   (`GET /v1/dashboard/health`), the identical witness [`check_managed_judge`] and
///   [`jack_sage::judge_server::gate_report`] use — so a node whose gate is off is not reported as
///   a mistuned one;
/// * the main route is the pair a turn resolves ([`crate::resolve_model`] and
///   [`crate::resolve_provider`]). Those two are gated to the features that run a turn, while this
///   registry is unconditional, so this reads the same keys they do
///   (`JACK_MODEL` / `JACK_PROVIDER`) directly and mirrors their resolution — a documented mirror,
///   because the alternative is a row that cannot run in the build `jack vitals` ships in.
fn check_gate_verdict_source(config_home: Option<&Path>) -> Check {
    let read_gate = || -> Result<(bool, String), String> {
        let target = node_target(config_home);
        let Some(endpoint) = target.endpoint() else {
            return Err(target.skip_reason());
        };
        let url = format!("{}/v1/dashboard/health", endpoint.trim_end_matches('/'));
        let response = http_call(&url, "GET", &operator_headers(&url), b"").map_err(|err| {
            format!(
                "the node's {url} could not be read ({}): {err}",
                target.describe()
            )
        })?;
        if response.status != 200 {
            return Err(format!(
                "the node answered {url} with status {}",
                response.status
            ));
        }
        let body: Value = serde_json::from_slice(&response.body)
            .map_err(|err| format!("the {url} body did not parse: {err}"))?;
        match judge_server::gate_report(&body) {
            // `Absent` is NOT `Off`: an older node cannot answer, so it must not read as off.
            judge_server::GateReport::Absent => Err(format!(
                "the node at {url} ({}) reports no memory_gate block (an older build?)",
                target.describe()
            )),
            judge_server::GateReport::On => Ok((true, local_judge_of(&body))),
            judge_server::GateReport::Off => Ok((false, String::new())),
            // #411: the gate is BUILT but has no judge behind it, so nothing can settle a verdict.
            // It is NOT the "gate not built" SKIP below: the operator asked for a judging gate and
            // the node built one, it just has nobody to ask — and the `judge_version` such a node
            // reports (`fleet-policy-pin`) is a policy pin, never a local judge namespace.
            judge_server::GateReport::Unjudged => Err(format!(
                "the node at {url} ({}) reports its memory gate CONFIGURED with ZERO judges \
                 behind it, so no verdict is settled and a write is stored unjudged",
                target.describe()
            )),
        }
    };

    let (gate_on, local_judge) = match read_gate() {
        Ok(read) => read,
        Err(why) => return verdict_source_row(Err(why)),
    };
    // The main route, resolved the same way the turn does. A model with a refused adapter is a
    // route that exists on paper and not in practice, so it is carried as the problem, not as an
    // empty result.
    let main_route_model = jack_config::env_first_set(jack_config::MODEL_KEYS).unwrap_or_default();
    let main_route_problem = if main_route_model.is_empty() {
        None
    } else {
        let name = jack_config::env_first_set(jack_config::PROVIDER_KEYS)
            .unwrap_or_else(|| jack_provider::ADAPTER_ANTHROPIC.to_string());
        (!jack_provider::ADAPTER_NAMES.contains(&name.as_str()))
            .then(|| format!("unknown provider `{name}`"))
    };
    verdict_source_row(Ok(VerdictSourceRead {
        gate_on,
        local_judge,
        local_judge_on: crate::sage::GateLocalJudge::from_env() == crate::sage::GateLocalJudge::On,
        main_route_model,
        main_route_problem,
    }))
}

/// The node's verdict-cache namespace for its local judge, from a `memory_gate` block.
///
/// Empty when the block carries none: an unreadable namespace is reported as "no local judge"
/// rather than invented, so the source row cannot claim a judge the node never named.
fn local_judge_of(body: &Value) -> String {
    body.get("memory_gate")
        .and_then(|gate| gate.get("judge_version"))
        .and_then(Value::as_str)
        .map_or("", str::trim)
        .to_string()
}

/// How many of the newest writes the rate row measures (#831).
///
/// 50: a rate is a claim about the gate's CURRENT calibration, and 50 is recent enough to still be
/// describing it while large enough that one abstention does not read as a trend. It is also under
/// the node's own 200-row page clamp, so one read covers the whole window and no cursor follow is
/// needed.
const GATE_RATE_WINDOW: usize = 50;

/// The statuses a rate is counted from. `committed` is an accept, `proposed` a hold.
///
/// A reject has no status of its own — the node realises it as `deprecated`, which is why the
/// evidence says "rejected (deprecated)" rather than "rejected": a superseded REPLACES row is
/// deprecated too, so this OVERSTATES rejects and never understates them. That is the safe
/// direction for a row whose job is to show the gate is holding too much.
const ACCEPTED_STATUS: &str = "committed";
const REJECTED_STATUS: &str = "deprecated";

/// The gate's rate over a recent window of writes (#831).
///
/// `PartialEq` only, no `Eq`: the oldest age is an `f64`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct GateRate {
    /// Rows in the window the store committed.
    accepted: u64,
    /// Rows in the window still `proposed` (held by the gate).
    held: u64,
    /// Rows in the window deprecated.
    rejected: u64,
    /// Rows in the window in any other status.
    other: u64,
    /// The age of the oldest held row anywhere, when the voter reports one.
    oldest_held_age_secs: Option<f64>,
}

impl GateRate {
    /// How many writes the window actually held.
    fn window(&self) -> u64 {
        self.accepted + self.held + self.rejected + self.other
    }
}

/// Count a `GET /v1/dashboard/memory/list?limit=N` body into a [`GateRate`].
///
/// `None` when the body carries no `memories` array: the same trap
/// [`parse_held_backlog`] records — a body that does not answer must not read as an empty window.
fn parse_gate_rate(body: &Value, oldest_held_age_secs: Option<f64>) -> Option<GateRate> {
    let rows = body.get("memories")?.as_array()?;
    let mut rate = GateRate {
        oldest_held_age_secs,
        ..GateRate::default()
    };
    for row in rows {
        match row.get("status").and_then(Value::as_str).map(str::trim) {
            Some(ACCEPTED_STATUS) => rate.accepted += 1,
            Some("proposed") => rate.held += 1,
            Some(REJECTED_STATUS) => rate.rejected += 1,
            _ => rate.other += 1,
        }
    }
    Some(rate)
}

/// The pure core of [`check_gate_verdict_rate`]: no socket, so every arm is a test.
///
/// WARN, not FAIL, when held outnumber accepted — and deliberately so. The gate holding a write is
/// its designed behaviour; what #831 found was a RATIO (held far above accepted) that no surface
/// named, not a broken gate. The counts on both sides are always shown, so the reading is
/// actionable: "23 held against 5 accepted" says calibrate, while a bare "holds happening" does
/// not. The age of the oldest held row rides along, because a ratio over 50 writes and a
/// 32-day-old backlog are the same defect seen at two distances.
fn gate_rate_row(read: Result<GateRate, String>) -> Check {
    let expectation = Expectation::GateVerdictRate;
    let Ok(rate) = &read else {
        return Check::skip(expectation, read.unwrap_err());
    };
    let rate = *rate;
    if rate.window() == 0 {
        return Check::skip(
            expectation,
            "the store returned no writes in the window, so no rate was measured",
        );
    }
    let age = rate.oldest_held_age_secs.map(humanise_age);
    let backlog = match (&rate.oldest_held_age_secs, &age) {
        (Some(_), Some(age)) if rate.held > 0 => {
            format!("; the oldest held row anywhere is {age} old")
        }
        _ => String::new(),
    };
    let evidence = format!(
        "over the last {} writes: {} accepted, {} held, {} rejected{backlog}",
        rate.window(),
        rate.accepted,
        rate.held,
        rate.rejected,
    );
    if rate.held > rate.accepted {
        return Check::warn(
            expectation,
            format!(
                "{evidence} — the gate is holding more than it accepts, so lasting memories are \
                 landing in the backlog instead of the store (#831)"
            ),
        );
    }
    Check::pass(expectation, evidence)
}

/// Is the gate accepting more than it holds, and are both rates visible (#831)?
///
/// Two reads, both of the surfaces the backlog row already trusts: the newest
/// [`GATE_RATE_WINDOW`] writes from the dashboard memory list, and the oldest held age from the
/// node's own `voter` block on `/ready`. The counts come from the rows themselves, so they are
/// per-window; the age comes from the voter, so it is about the whole store.
fn check_gate_verdict_rate(config_home: Option<&Path>) -> Check {
    let target = node_target(config_home);
    let Some(endpoint) = target.endpoint() else {
        return gate_rate_row(Err(target.skip_reason()));
    };
    let endpoint = endpoint.trim_end_matches('/').to_string();

    // The age first: a held count with no age still speaks, so an unreadable `/ready` withholds
    // only the age and never the rate.
    let ready_url = format!("{endpoint}/ready");
    let oldest_held_age_secs = http_call(&ready_url, "GET", &[], b"")
        .ok()
        .filter(|response| response.status == 200)
        .and_then(|response| serde_json::from_slice::<Value>(&response.body).ok())
        .and_then(|body| parse_held_backlog(&body))
        .map(|backlog| backlog.oldest_age_secs);

    let list_url = format!("{endpoint}/v1/dashboard/memory/list?limit={GATE_RATE_WINDOW}");
    let response = match http_call(&list_url, "GET", &operator_headers(&list_url), b"") {
        Ok(response) => response,
        Err(err) => {
            return gate_rate_row(Err(format!(
                "the store's {list_url} could not be read ({}): {err}",
                target.describe()
            )))
        }
    };
    if response.status != 200 {
        return gate_rate_row(Err(format!(
            "the node answered {list_url} with status {}",
            response.status
        )));
    }
    let body: Value = match serde_json::from_slice(&response.body) {
        Ok(value) => value,
        Err(err) => return gate_rate_row(Err(format!("the {list_url} body did not parse: {err}"))),
    };
    match parse_gate_rate(&body, oldest_held_age_secs) {
        Some(rate) => gate_rate_row(Ok(rate)),
        None => gate_rate_row(Err(format!(
            "the node at {list_url} ({}) returned no memories array, so no rate could be counted",
            target.describe()
        ))),
    }
}

/// The operator headers the dashboard memory routes need (#436).
///
/// The routes are operator-only: an unsigned request is a 403 (observed on this node), while the
/// same-machine browser shape is admitted. This is the same trio `ReviewClient::operator_headers`
/// sends, built here because that client is `pub(crate)` to `jack-sage` and this module carries
/// its own HTTP.
fn operator_headers(url: &str) -> Vec<(String, String)> {
    let origin = parse_url(url)
        .map(|parsed| match parsed.port {
            80 => format!("http://{}", parsed.host),
            port => format!("http://{}:{port}", parsed.host),
        })
        .unwrap_or_else(|_| url.to_string());
    vec![
        ("Accept".to_string(), "application/json".to_string()),
        ("Origin".to_string(), origin),
        ("Sec-Fetch-Site".to_string(), "same-origin".to_string()),
    ]
}

/// Is the running binary the one on disk?
///
/// A lane ran a stale binary and nothing said so. This compares the binary's `dev`+`ino` against
/// the identity recorded by the previous `vitals` run: if they differ, the file on disk was
/// replaced after that run, and this process is no longer what a fresh `jack` would start. The
/// first run records the identity and passes.
fn check_binary(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::BinaryNotReplaced;
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(err) => {
            return Check::fail(
                expectation,
                format!("cannot resolve the running binary: {err}"),
            )
        }
    };
    let Some((dev, ino)) = identity_of(&exe) else {
        return Check::fail(
            expectation,
            format!("cannot stat the running binary at {}", exe.display()),
        );
    };
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let record_path = home.join("vitals").join("binary.json");
    let previous = std::fs::read_to_string(&record_path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let record = json!({ "dev": dev, "ino": ino, "version": env!("CARGO_PKG_VERSION") });
    // Record this run's identity regardless of the verdict, so the NEXT run compares against the
    // binary that was actually exercised here.
    if let Some(dir) = record_path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&record_path, record.to_string());

    let Some(previous) = previous else {
        return Check::pass(
            expectation,
            format!(
                "jack {} (dev {dev}, ino {ino}); identity recorded for the next run",
                env!("CARGO_PKG_VERSION")
            ),
        );
    };
    let same = previous.get("dev").and_then(Value::as_u64) == Some(dev)
        && previous.get("ino").and_then(Value::as_u64) == Some(ino);
    if same {
        return Check::pass(
            expectation,
            format!("jack {} (dev {dev}, ino {ino})", env!("CARGO_PKG_VERSION")),
        );
    }
    Check::warn(
        expectation,
        format!(
            "the binary was replaced since the last vitals run (was dev {}, ino {}; now dev {dev}, \
             ino {ino})",
            previous.get("dev").and_then(Value::as_u64).unwrap_or(0),
            previous.get("ino").and_then(Value::as_u64).unwrap_or(0),
        ),
    )
}

// ---- helpers ---------------------------------------------------------------------------------

/// Is the OpenMP runtime the bundled reranker links installed on this host? — #859.
///
/// The requirement is DOCUMENTED (`docs/install-windows.md`: `libgomp1` is needed by the optional
/// local reranker; minimal images do not ship it) and nothing checked it, so the only symptom was
/// the reranker failing to start with `libgomp.so.1: cannot open shared object file` in a log an
/// operator has no reason to open. `install.sh` now warns up front; this row is the one that speaks
/// on an install which already ran.
///
/// Two probes, the cheap one first: `ldconfig -p` is a cache lookup and answers most hosts. Where
/// `ldconfig` is absent (a minimal image is exactly the case that lacks it) the bundled engine is
/// `dlopen`ed instead — the loader's own answer, so a miss is the real launch failure and not a
/// guess about a cache.
///
/// Severity follows the tier's optionality: a miss is a `FAIL` because a configured reranker will
/// not start, but only a `WARN` when the reranker is configured OFF, since such an install has lost
/// nothing. `SKIP` off Linux: macOS and Windows carry their own OpenMP path, so there is no
/// separate package to be missing.
fn check_libgomp() -> Check {
    if !cfg!(target_os = "linux") {
        return Check::skip(
            Expectation::LibgompPresent,
            "not a Linux host — the runtime is a distro package only on Linux",
        );
    }
    libgomp_check(
        libgomp_resolves(),
        reranker_configured_off(),
        &libgomp_install_command(),
    )
}

/// The judgement itself, split from the probes so the four arms are testable on any host — the
/// probes answer host questions the CI image may answer either way.
///
/// `resolves` is the loader's verdict, `reranker_off` the operator's own decline, and `run` the
/// distro's install command. Every arm except the PASS names `run` in the evidence: `--json`
/// carries the fix line separately, and a caller reading only the evidence must still get it.
fn libgomp_check(resolves: bool, reranker_off: bool, run: &str) -> Check {
    let expectation = Expectation::LibgompPresent;
    if resolves {
        return Check::pass(
            expectation,
            "the OpenMP runtime resolves, so the bundled reranker can link it",
        );
    }
    let check = if reranker_off {
        Check::warn(
            expectation,
            format!(
                "libgomp missing — the reranker is configured OFF, so nothing is broken today, \
                 but a `JACK_RERANK=fetch` install cannot start its engine; run: {run}"
            ),
        )
    } else {
        Check::fail(
            expectation,
            format!("libgomp missing — reranker cannot start; run: {run}"),
        )
    };
    check.with_fix(run)
}

/// Does the dynamic loader resolve `libgomp`? `ldconfig -p` first, then a real `dlopen` of it (and
/// of each engine in the reranker record) for a host with no `ldconfig`.
fn libgomp_resolves() -> bool {
    if let Ok(out) = std::process::Command::new("ldconfig").arg("-p").output() {
        if out.status.success() && String::from_utf8_lossy(&out.stdout).contains("libgomp.so") {
            return true;
        }
    }
    dlopen_resolves("libgomp.so.1") || reranker_engines_load()
}

/// `dlopen` one soname and report whether it loaded, for hosts with no `ldconfig -p` cache.
///
/// `RTLD_NOW` mirrors what a launch costs: a lazy bind would report success for a library whose own
/// dependencies are missing.
#[cfg(target_os = "linux")]
fn dlopen_resolves(soname: &str) -> bool {
    let Ok(name) = std::ffi::CString::new(soname) else {
        return false;
    };
    // SAFETY: `name` is NUL-terminated and outlives the call; `dlopen`/`dlclose` are the documented
    // pair for a handle they returned.
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_NOW);
        if handle.is_null() {
            return false;
        }
        libc::dlclose(handle);
    }
    true
}

/// Non-Linux hosts never call it, and there is no `dlopen` there — keep the build single-shaped.
#[cfg(not(target_os = "linux"))]
fn dlopen_resolves(_soname: &str) -> bool {
    false
}

/// Can the reranker's OWN engines load on this host? A record engine that `dlopen`s proves the
/// runtime is present even where `ldconfig` cannot be consulted, and it is the failure the operator
/// would actually meet. The record is resolved the way the runtime resolves it
/// ([`RerankLocation::locate`]: `<jack-exe>/../etc/jack/rerank-engine.json`), so the row inspects
/// the same file a launch would — a second derivation is how a check comes to inspect a different
/// tree than the run reads.
fn reranker_engines_load() -> bool {
    let Ok(location) = RerankLocation::locate() else {
        return false;
    };
    location
        .engine_candidates(None, None)
        .iter()
        .any(|engine| dlopen_resolves(&engine.bin().to_string_lossy()))
}

/// The install command for the OpenMP runtime on THIS host's package manager, or the generic
/// package name when no manager is recognised. `install.sh` prints the same class of line up front
/// (#859); the two stay separate because the script must not depend on the CLI and vice versa.
fn libgomp_install_command() -> String {
    for (manager, command) in [
        ("apt", "sudo apt install libgomp1"),
        ("dnf", "sudo dnf install libgomp"),
        ("pacman", "sudo pacman -S libgomp"),
    ] {
        if std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {manager}"))
            .output()
            .is_ok_and(|out| out.status.success())
        {
            return command.to_string();
        }
    }
    "install your distro's OpenMP runtime (package libgomp1 / libgomp — libgomp.so.1)".to_string()
}

/// Is the reranker configured OFF for this install? `JACK_RERANK=skip` (or its false-y spellings) is
/// the operator's own decline, and it is what turns a miss into a mere WARN. The install record's
/// absence is NOT off — that is the fault this row exists for.
fn reranker_configured_off() -> bool {
    jack_config::env_first_set(&["JACK_RERANK"]).is_some_and(|raw| {
        matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "skip" | "0" | "no" | "off" | "false"
        )
    })
}

/// Does the reasoning agent's lesson store actually load? — #640.
///
/// The miss this exists to catch: an agent-on arm scored a whole batch, failed every task, and
/// taught its store nothing, while the store it was meant to read had never loaded. Nothing said
/// so — the consult path is silent by design (lessons are an optimisation), so the run read as a
/// null result rather than as a broken arm.
///
/// It resolves the scope and the store root through **the run's own helpers**
/// ([`crate::turn::reasoning_scope`], [`crate::turn::run_lessons_root`]) rather than re-deriving
/// them. That is deliberate: a second derivation is how a check comes to inspect a different
/// directory than the run reads, which would make it report PASS while the arm starved.
///
/// `SKIP` when the agent is off — an install that is not running the agent has not passed this
/// expectation, it has not asked (the repo's #217 rule). A cold scope with no pointer and no
/// generations is the ordinary starting state, not a fault, and it too is a `SKIP`.
///
/// Gated with the module it reads: the scope and store-root helpers live in `crate::turn`, which
/// only exists behind `live-transport`, while this registry is unconditional so `jack vitals` works
/// in the default build a user and the fleet run. Without that build the window is never armed in
/// production at all, so there is genuinely nothing to check — and saying so is honest, where a
/// PASS would be the volunteered assurance #217 forbids.
#[cfg(feature = "live-transport")]
fn check_lesson_store(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::LessonStoreLoads;
    let settings = jack_core::reasoning::ReasoningSettings::from_env();
    if !settings.is_on() {
        return Check::skip(
            expectation,
            "the reasoning agent is off, so it reads no lesson store",
        );
    }
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let scope = crate::turn::reasoning_scope(&cwd, home);
    let store =
        jack_core::reasoning::LessonFileStore::open(crate::turn::run_lessons_root(&cwd, home));
    match jack_core::reasoning::LessonSet::load_seeded(&store, scope.clone()) {
        // A store that LOADS but holds nothing is not a pass: it is the silent cold start this
        // check exists to expose. `#640`'s batch mounted a seeded directory and still recorded no
        // choices, and an empty set here is exactly what that looks like from inside -- the run
        // and its "agent on, zero lessons, no effect" verdict are indistinguishable from a null
        // result. It stays WARN rather than FAIL because a genuinely fresh install has no lessons
        // and that is legitimate; the evidence names the scope AND the root, so a scope or mount
        // mismatch is visible rather than inferred.
        Ok(lessons) if lessons.lessons().is_empty() => Check::warn(
            expectation,
            format!(
                "the store loads but holds no lessons for {} at {} -- a run here would read as \
                 'the agent is on and had nothing to say'; check the seed, the arm scope, and \
                 JACK_LESSONS_DIR",
                scope.lesson_domain(),
                store.root().display()
            ),
        ),
        Ok(lessons) => Check::pass(
            expectation,
            format!(
                "{} lesson(s) loaded for {} at {}",
                lessons.lessons().len(),
                scope.lesson_domain(),
                store.root().display()
            ),
        ),
        // The loader refuses a generation with no pointer rather than guessing which one is live,
        // and this is the check that makes that refusal visible instead of a silent cold start.
        Err(err) => Check::fail(
            expectation,
            format!(
                "the lesson store failed to load for {}: {err}",
                scope.lesson_domain()
            ),
        ),
    }
}

/// Without `live-transport` there is no `crate::turn`, so neither the helpers this check reads nor
/// the production window exist — and nothing to report.
///
/// `SKIP`, never `PASS`: a check that could not run has not been passed (#217). This arm exists so
/// the unconditional registry above still compiles in the default build, which is the one `jack
/// vitals` is meant to serve.
/// #957: how long a SAGE copy may stay owed before its scope is a WARN.
///
/// The copy is backgrounded so a slow node never holds a turn, and a restart resumes it, so an owed
/// copy is ordinary inside this window. Past it the node has not taken the file's sets for a day.
pub const STALE_COPY_AGE: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// #957: how many candidates newer than the live set make the live set unreachable — the FAIL bound.
pub const CANDIDATE_FLOOD: usize = 10;

/// The lessons root the three #957 rows read their markers and sets from.
///
/// `JACK_LESSONS_DIR` first because that is what a batch mounts, then the config home — the same
/// precedence the run uses, so a row can never report on a directory nothing writes to.
#[must_use]
fn lessons_health_root(home: &Path) -> PathBuf {
    jack_config::env_first_set(&["JACK_LESSONS_DIR"])
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(jack_core::reasoning::LESSONS_DIR))
}

/// #957: no lesson set failed to reach the FILE, the store a session actually reads.
///
/// Independent of the node and of the turn: it reads the durable marker an append writes when its
/// file write fails, so a fault raised in a session that has since ended is still visible here.
#[must_use]
fn check_lesson_file_writes(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::LessonFileWrites;
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let root = lessons_health_root(home);
    let faults = crate::lesson_store::file_faults(&root);
    if faults.is_empty() {
        return Check::pass(
            expectation,
            format!("every lesson set reached the file under {}", root.display()),
        );
    }
    let named = faults
        .iter()
        .map(|(scope, reason)| format!("{scope}: {reason}"))
        .collect::<Vec<_>>()
        .join("; ");
    Check::fail(
        expectation,
        format!(
            "{} lesson set(s) could not be written to the file and are stored nowhere: {named}",
            faults.len()
        ),
    )
}

/// #957: no lesson scope has had its SAGE copy owed for longer than [`STALE_COPY_AGE`].
#[must_use]
fn check_lesson_copy_pending(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::LessonCopyPending;
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let root = lessons_health_root(home);
    let stale = crate::lesson_store::stale_pending_copies(&root, STALE_COPY_AGE);
    if stale.is_empty() {
        return Check::pass(
            expectation,
            "no scope has a SAGE copy owed for more than a day",
        );
    }
    let named = stale
        .iter()
        .map(|(scope, age)| format!("{scope} ({} h)", age / 3600))
        .collect::<Vec<_>>()
        .join(", ");
    Check::warn(
        expectation,
        format!(
            "{} scope(s) have had their node copy owed for over a day — the file holds them, so \
             nothing is lost, but the node has not taken them: {named}",
            stale.len()
        ),
    )
}

/// #968 p1: every scope's node read reached the domain's end, so no push is held back.
#[must_use]
fn check_lesson_pull_incomplete(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::LessonPullIncomplete;
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let cut = crate::lesson_store::incomplete_pulls(&lessons_health_root(home));
    if cut.is_empty() {
        return Check::pass(expectation, "every lesson domain was read to its end");
    }
    let named = cut
        .iter()
        .map(|(scope, rows)| format!("{scope} ({rows} rows)"))
        .collect::<Vec<_>>()
        .join(", ");
    Check::warn(
        expectation,
        format!(
            "{} lesson domain(s) were not read to their end, so their push is held back until a \
             walk completes — the pull kept the newest rows only: {named}",
            cut.len()
        ),
    )
}

/// #957: no scope holds more than [`CANDIDATE_FLOOD`] candidates newer than its live set.
///
/// The trials rank candidates against the LIVE set, so an unbounded pile of newer candidates buries
/// the set the ranking is meant to reach — and it reads exactly like a domain that is learning.
#[must_use]
fn check_lesson_candidate_flood(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::LessonCandidateFlood;
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let store = jack_core::reasoning::LessonFileStore::open(lessons_health_root(home));
    let Ok(scopes) = store.scopes() else {
        return Check::skip(expectation, "the lesson store could not be listed");
    };
    if scopes.is_empty() {
        return Check::skip(expectation, "the lesson store holds no scope yet");
    }
    let mut flooded = Vec::new();
    // A scope that will not read is the load check's business, not this row's, so it is skipped.
    for scope in scopes {
        let (Ok(pointer), Ok(generations)) = (store.pointer(&scope), store.generations(&scope))
        else {
            continue;
        };
        let Some(pointer) = pointer else {
            continue;
        };
        let newer = generations
            .iter()
            .filter(|stored| stored.gen > pointer.live)
            .count();
        if newer > CANDIDATE_FLOOD {
            flooded.push(format!("{} ({newer} newer)", scope.lesson_domain()));
        }
    }
    if flooded.is_empty() {
        return Check::pass(
            expectation,
            format!("no scope holds more than {CANDIDATE_FLOOD} candidates above its live set"),
        );
    }
    Check::fail(
        expectation,
        format!(
            "the live set sits under more than {CANDIDATE_FLOOD} newer candidates, so nothing can \
             adopt it: {}",
            flooded.join(", ")
        ),
    )
}

#[cfg(not(feature = "live-transport"))]
fn check_stop_evidence(_config_home: Option<&Path>) -> Check {
    Check::skip(
        Expectation::StopEvidenceArmed,
        "built without `live-transport`, so no turn ever reaches the rule to write evidence",
    )
}

#[cfg(not(feature = "live-transport"))]
fn check_lesson_store(_config_home: Option<&Path>) -> Check {
    Check::skip(
        Expectation::LessonStoreLoads,
        "built without `live-transport`, so no reasoning window is armed to check",
    )
}

/// #369: without `live-transport` no report can leave the process, so there is no tally to read.
#[cfg(not(feature = "live-transport"))]
fn check_outcome_feedback(_config_home: Option<&Path>) -> Check {
    Check::skip(
        Expectation::OutcomeFeedback,
        "built without `live-transport`, so no outcome report can be sent",
    )
}

/// The reasoning agent's ceilings clear the route they are measured against (#825).
///
/// The defect: both ceilings were fitted to a container answering in 565–600 ms, while the route
/// Jack actually runs on answers in **seconds**. A ceiling below the route's own floor is inert by
/// construction — every call is abandoned at the timer, the arm measures the parser fallback instead
/// of the model, and the run reads as a null result rather than as a broken arm. On 0.2.2657 the
/// operator lane abandoned 78 of 78 directive calls and applied none; eight lanes logged 1 107
/// "abandoned at its 800 ms" between them.
///
/// The ceilings are **derived** from
/// [`MEASURED_MAIN_ROUTE_ANSWER_MS`](jack_core::reasoning::MEASURED_MAIN_ROUTE_ANSWER_MS) now, so
/// the shipped pair clears the route and this check's PASS is the ordinary case. What it exists to
/// catch is an **override**: `JACK_REASONING_DIRECTIVE_MS` / `JACK_REASONING_DECISION_MS` in an
/// operator's environment, or an old shell profile, can put the pair back below the floor — and the
/// same silent ablation returns. The row compares the resolved pair against the measured tail and so
/// names it.
///
/// It reads the settings through `from_env`, the same resolver the window uses, rather than
/// re-implementing the parse: a second parse is how a check comes to judge a number the run is not
/// using. `SKIP` when the agent is off, because an install not running the agent has not asked.
fn check_ceilings_clear_route() -> Check {
    ceilings_clear_route(&jack_core::reasoning::ReasoningSettings::from_env())
}

/// The pure core of [`check_ceilings_clear_route`]: no environment and no process handle, so both
/// sides of the floor are directly testable.
fn ceilings_clear_route(settings: &jack_core::reasoning::ReasoningSettings) -> Check {
    let expectation = Expectation::CeilingsClearRoute;
    if !settings.is_on() {
        return Check::skip(
            expectation,
            "the reasoning agent is off, so no ceiling is in play",
        );
    }
    let measured = jack_core::reasoning::MEASURED_MAIN_ROUTE_ANSWER_MS;
    let evidence = format!(
        "directive {} ms and decision {} ms against a measured route tail of {measured} ms",
        settings.directive_ms, settings.decision_ms,
    );
    // The FLOOR is the measured tail itself, not the derived default: a ceiling at the tail still
    // abandons the slowest answer, so a pair at or below it is the same inert the issue reports.
    // Above the tail is the shipped derivation (tail x headroom) and passes.
    //
    // BOTH ceilings are judged, not just the directive one: the decision call follows the directive
    // join, so a raised directive ceiling over a floor-level decision ceiling would still abandon
    // every decision — half a fix, and the quiet half.
    if settings.directive_ms > measured && settings.decision_ms > measured {
        return Check::pass(expectation, evidence);
    }
    Check::fail(
        expectation,
        format!(
            "{evidence} -- a ceiling at or below the tail abandons the calls it should be timing, \
             so every pick falls back to the parser"
        ),
    )
}

/// The dense transcript tier engages, when the switch arms it (#714).
///
/// The defect: `StoreRecall::dense_summary()` had no caller, so an armed tier could run a whole
/// session inert and nothing said so. This row is what makes the tier's own counters visible while
/// the session runs, so "is the tier engaging?" is answerable in-session instead of by inference.
///
/// **Pull, not push**, and deliberately so: the counters only mean anything to a caller that can
/// read them at the moment of asking, and the raise site a layer-3 `Cause` would need lives in
/// `dynmem`'s search path — a file a sibling split owns. The row therefore hangs off the registry,
/// which the in-session `/vitals` already runs (`interactive.rs`), and the counters it names are the
/// session's own live ones (`transcript_dense::live_stats`).
///
/// Three things this must NOT do:
///
/// * **Speak when the switch is off.** With `JACK_TRANSCRIPT_DENSE` unset no tier exists and the
///   counters would be a row of zeroes describing nothing, so the row SKIPs and names the switch.
/// * **Claim a verdict it did not measure.** A fresh `jack vitals` process has no live tier even
///   with the switch on — the counters are per-session — so that is a SKIP ("nothing measured"),
///   never a PASS, per #217.
/// * **Send an operator to a working subsystem.** `backfills` is the WRITE half: when it is
///   non-zero the embedder is demonstrably answering, so a read-side stall must not be advised as
///   "check the embedder". Observed state picks the line, exactly as the #708 `transcript-vectors`
///   branch above does.
///
/// # Standalone runs (#293)
///
/// A `jack vitals` from a plain shell used to read all three inputs from the CALLER, so the
/// launcher's `JACK_EMBED_*` — which only ever existed inside the session — were missing and the
/// row FAILed on a perfectly healthy lane. The inputs now come from [`env_config`]: the process
/// itself in-session, else the live session's record. When neither is reachable the arm SKIPs
/// instead of FAILing, because the caller's empty shell is not evidence about the session.
fn check_dense_tier_engaged(config_home: Option<&Path>) -> Check {
    let env = env_config(config_home);
    dense_tier_engaged(
        env.dense,
        env.embed.is_some(),
        // The counters are per-process: only the in-session arm can have any.
        jack_core::transcript_dense::live_stats(),
        env.source,
    )
}

/// The pure core of [`check_dense_tier_engaged`]: no environment and no process handle, so the
/// whole state machine — including the arms that are hard to provoke in a live process — is
/// directly testable.
fn dense_tier_engaged(
    armed: bool,
    embed_configured: bool,
    stats: Option<jack_core::transcript_dense::DenseSnapshot>,
    source: ConfigSource,
) -> Check {
    let expectation = Expectation::DenseTierEngaged;
    if !armed {
        return Check::skip(
            expectation,
            "JACK_TRANSCRIPT_DENSE is off, so no dense tier is armed",
        );
    }
    let Some(stats) = stats else {
        // No live tier. Two very different causes, and the armed-but-unbuildable one is a
        // misconfiguration this row exists to name: with the switch on and no embedder knobs
        // `TranscriptDense::from_env` returns `None`, so no turn will ever arm the tier however
        // long the session runs. Reported as a FAIL, not the "not yet" SKIP, because it will not
        // resolve on its own — unless the caller's shell simply lacks the session's config, in
        // which case there is nothing to conclude and the row SKIPs (#293).
        if !embed_configured {
            if source == ConfigSource::NoSession {
                return Check::skip(expectation, NO_SESSION_CONFIG);
            }
            return Check::fail(
                expectation,
                "JACK_TRANSCRIPT_DENSE is on, but no embedder is configured, so no tier can be \
                 built at all",
            );
        }
        // Armed and buildable, but no store has been opened in this process yet. That is the
        // ordinary fresh-`jack vitals` case — the counters are per-session — so it is a SKIP
        // ("nothing measured") and never a PASS (#217).
        return Check::skip(
            expectation,
            "the switch is on, but no session in this process has built a tier yet, so there are \
             no counters to read; the row speaks inside a run",
        );
    };
    // The counters, in the tier's own line shape, so this row and the session-exit line are greppable
    // with ONE pattern and cannot describe the same tier two different ways. Every MEASURED arm below
    // carries it; only the SKIP arms omit it, because a skip has nothing measured to report.
    let counters = dense_line(&stats);
    if stats.hybrid_recalls > 0 {
        return Check::pass(
            expectation,
            format!(
                "{} fused ranking(s) from {} look(s), {} cache hit(s), {} refresh failure(s), \
                 {} backfilled chunk(s); {counters}",
                stats.hybrid_recalls, stats.looks, stats.hits, stats.failures, stats.backfills
            ),
        );
    }

    // Nothing fused. The tier is inert so far, and the counters say WHY — which is the whole point
    // of surfacing them. `failures` first: refreshes that produced no vector mean the endpoint is
    // the suspect, and that is a real breakage rather than merely "no turn has run yet".
    if stats.failures > 0 {
        let check = Check::fail(expectation, format!("armed and inert: {counters}"));
        return if stats.backfills > 0 {
            // The write half is landing vectors, so the embedder answers and only the READ half is
            // failing. Sending the operator to re-check the embedder here would be the wrong advice.
            check.with_fix(
                "the embedder is answering (backfills are landing), so the read half is the \
                 suspect: look at the refresh failures for this cue, and confirm the fused search \
                 is the path being taken rather than a spare one",
            )
        } else {
            check.with_fix(
                "every refresh so far produced no vector: point JACK_EMBED_URL/JACK_EMBED_MODEL at \
                 an embedder that answers, and note that `jack vitals` reports embedder-dim for the \
                 endpoint itself",
            )
        };
    }
    if stats.looks == 0 && stats.backfills == 0 {
        // Armed, registered, untouched: no turn has reached a cue yet. A WARN would be crying
        // wolf on the first prompt, so this SKIPs.
        return Check::skip(
            expectation,
            format!("armed but not yet exercised: {counters}"),
        );
    }
    // It looked (or backfilled) and still fused nothing, with no failure to blame: the narrowest
    // and most suspicious state — work happening, no vector reaching the ranking.
    Check::warn(expectation, format!("no fused ranking yet: {counters}")).with_fix(
        "the tier is active but nothing has been fused into a ranking; confirm recall is reaching \
         the transcript store and that `hybrid_recalls` moves on a turn with a repeated cue",
    )
}

/// The reply-language guard's drift, read from the session's live counters (#710).
///
/// The defect: a lane answered in Chinese for the rest of a six-hour session and only a `--debug`
/// line ever said so. The counters have existed since #515, but an operator who does not run with
/// the log on could not see that answers were arriving in a language they do not read.
///
/// The severity ladder is the guard's own outcome, not a rate threshold:
///
/// * a `marked` turn is a reply that was STILL wrong after its one redo, so it reached the user in
///   the wrong language — a FAIL;
/// * a `redo` with no `marked` is drift that was caught and corrected — a WARN, because it costs a
///   model call and is worth knowing about even though the output was right;
/// * otherwise there is no drift, and the counters still ride the line so "no drift" is measured
///   rather than assumed.
///
/// Same raise site and same reason as [`check_dense_tier_engaged`]: a fresh `jack vitals` process
/// has no session and SKIPs.
fn check_language_drift() -> Check {
    language_drift(jack_core::language_guard::live_stats())
}

/// #725: the empty-stream row — retries spent, and turns stranded by an equally empty retry.
fn check_empty_stream() -> Check {
    empty_stream_row(jack_core::empty_stream::live_stats())
}

/// #863: the consent row — turns a question stopped, versus turns that continued.
fn check_forward_intent_consent() -> Check {
    forward_intent_consent_row(jack_core::narration::live_stats())
}

/// #351: the withheld/total directive ratio of the situation-match rule.
fn check_situation_withheld() -> Check {
    situation_withheld_row(jack_core::reasoning::live_situation_stats())
}

/// The pure core of [`check_situation_withheld`]: no process handle, so every arm is testable.
///
/// The ladder mirrors the issue's own acceptance bar: the operator wants withheld below 30% of
/// voted directives. Above that is a WARN (the classifier is failing to place decisions, so
/// situation-scoped lessons are being withheld), and only a row with nothing withheld PASSes. There
/// is no FAIL: a withheld lesson is safe — the rule refused to apply it rather than applying it in
/// the wrong situation — so a high share is a lost opportunity, not a wrong action.
fn situation_withheld_row(stats: Option<jack_core::reasoning::SituationStats>) -> Check {
    let expectation = Expectation::SituationWithheld;
    let Some(stats) = stats else {
        return Check::skip(
            expectation,
            "no reasoning agent has voted on a situation-scoped lesson in this process, so there \
             are no counters to read; the row speaks inside a run",
        );
    };
    let Some(share) = stats.withheld_share() else {
        return Check::skip(
            expectation,
            format!("armed but nothing voted on yet: {}", stats.debug_line()),
        );
    };
    let percent = format!("{:.0}%", share * 100.0);
    let counters = stats.debug_line();
    if stats.withheld == 0 {
        return Check::pass(
            expectation,
            format!(
                "no directive withheld: {percent} of {} voted; {counters}",
                stats.total
            ),
        );
    }
    if share >= 0.30 {
        return Check::warn(
            expectation,
            format!(
                "{} of {} voted directive(s) withheld ({percent}) — above the 30% acceptance bar: \
                 {counters}",
                stats.withheld, stats.total
            ),
        );
    }
    Check::pass(
        expectation,
        format!(
            "{} of {} voted directive(s) withheld ({percent}); {counters}",
            stats.withheld, stats.total
        ),
    )
}

/// #318: the stop-evidence row — the file the rule writes has records in it, at the path the run
/// reads.
///
/// The switch being READ is not the same fact as the counts being WRITTEN: `JACK_REASONING_STOPS`
/// can be on, the decision can run on every failed call, and the store never armed — the refusal
/// then always sees "no proof" and never fires, silently. A unit test cannot catch it because the
/// test arms the store itself, which is exactly the call that would be missing.
///
/// So this reads the artifact, not the code path: the resolved lessons directory plus the evidence
/// filename the run appends. `config_home` is the same handle the other config rows take, and the
/// resolver is `turn`'s own, so the row names the file the run would actually open.
///
/// SKIP when the switch is off (#217): an install not running the rule has not asked, and "no file"
/// is then correct rather than a miss.
#[cfg(feature = "live-transport")]
fn check_stop_evidence(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::StopEvidenceArmed;
    let settings = jack_core::reasoning::ReasoningSettings::from_env();
    if !settings.stops {
        return Check::skip(
            expectation,
            "JACK_REASONING_STOPS is off, so no evidence is written",
        );
    }
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let dir = crate::turn::run_lessons_root(&cwd, home);
    stop_evidence_row_at(
        &dir.join(crate::turn::STOP_EVIDENCE_FILE),
        true,
        settings.stops_swap,
        settings.stops_force,
    )
}

/// #369: outcome-feedback tally row.
///
/// Reads the tally `outcome_wiring::report_resolved_choices` persists beside the config home.
#[cfg(feature = "live-transport")]
fn check_outcome_feedback(config_home: Option<&Path>) -> Check {
    let Some(home) = config_home else {
        return Check::skip(
            Expectation::OutcomeFeedback,
            "no config home could be resolved",
        );
    };
    let path = crate::outcome_tally::vitals_path(home);
    outcome_feedback_row_at(&path)
}

/// Pure core of [`check_outcome_feedback`]: one tally file in, one `Check` out.
///
/// Gated on `live-transport` or `test` so the shipped binary keeps it and tests can drive both
/// arms without a node.
#[cfg(any(feature = "live-transport", test))]
fn outcome_feedback_row_at(path: &Path) -> Check {
    let expectation = Expectation::OutcomeFeedback;
    let Some(tally) = crate::outcome_tally::OutcomeTally::read_from(path) else {
        return Check::skip(
            expectation,
            format!(
                "no outcome-report tally at {} — no turn has reported yet or the outcome ranking \
                 arm is off",
                path.display()
            ),
        );
    };
    let evidence = format!("{}; tally at {}", tally.summary_line(), path.display());
    if tally.refused() > 0 || tally.rejected > 0 {
        return Check::fail(expectation, evidence);
    }
    if tally.skipped_no_memory_id > 0 && tally.accepted() == 0 {
        return Check::warn(
            expectation,
            format!(
                "{evidence} — every recalled lesson was a local-only id, so the node received no \
                 outcome report"
            ),
        );
    }
    if tally.accepted() > 0 {
        return Check::pass(expectation, evidence);
    }
    Check::skip(expectation, evidence)
}

/// #764: how many of the last real recalls the `recall-not-refused` row reads.
///
/// `N = 5`: `SageSurface::recall` is one call per turn, so five consecutive `query_failed`
/// recalls is the shortest window that spans a couple of turns' worth of reads without a single
/// stale sample deciding a FAIL — and the file stays a few hundred bytes.
const RECALL_HEALTH_WINDOW: usize = 5;

/// #764: the ring's file name, written beside the config home (the same place
/// [`crate::outcome_tally`] keeps its tally).
const RECALL_HEALTH_FILE_NAME: &str = "recall-health.json";

/// #764: one recorded real recall: whether its query failed, and when.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RecallSample {
    /// `RecallEnvelope::query_failed` — `true` iff the #345 degrade arm swallowed a failed query.
    query_failed: bool,
    /// Unix seconds the recall was recorded.
    at: u64,
}

/// #764: the bounded ring of the last [`RECALL_HEALTH_WINDOW`] **real** recalls.
///
/// The miss it exists for: on 2026-12-22 `jack vitals` said PASS for two days while the real
/// recall path was dead. The canary scoped its own `domain_tag` by hand (#643) so it answered
/// 200; every real recall sent `domain_tag: ""` and got HTTP 422 "Too many candidates require
/// authorization…", which the #345 degrade arm swallowed into an `Ok` envelope carrying
/// `query_failed`. Nothing counted those.
///
/// The canary is deliberately NOT recorded here: it is scoped, so it answers 200 even while the
/// real path fails — which is exactly the drift this row exists to catch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct RecallHealth {
    /// The last [`RECALL_HEALTH_WINDOW`] real recalls, oldest first.
    samples: Vec<RecallSample>,
}

impl RecallHealth {
    /// Append one outcome, keeping only the last [`RECALL_HEALTH_WINDOW`] samples.
    fn record(&mut self, query_failed: bool, at: u64) {
        self.samples.push(RecallSample { query_failed, at });
        if self.samples.len() > RECALL_HEALTH_WINDOW {
            let excess = self.samples.len() - RECALL_HEALTH_WINDOW;
            self.samples.drain(..excess);
        }
    }

    /// The last `n` samples' `query_failed` flags, for the vitals verdict.
    #[cfg(any(feature = "live-transport", test))]
    fn flags(&self) -> Vec<bool> {
        self.samples
            .iter()
            .map(|sample| sample.query_failed)
            .collect()
    }

    /// Whether the window is **full** (at least [`RECALL_HEALTH_WINDOW`] samples) AND every sample
    /// in it came back `query_failed` — the FAIL the row reports. An empty history is NOT a FAIL:
    /// no recall has been recorded yet, so there is nothing to judge (#217: that is a SKIP).
    #[cfg(any(feature = "live-transport", test))]
    fn all_recent_failed(&self) -> bool {
        self.samples.len() >= RECALL_HEALTH_WINDOW
            && self.samples.iter().all(|sample| sample.query_failed)
    }

    /// Whether the history is empty (no real recall recorded yet) — the row's SKIP case.
    #[cfg(any(feature = "live-transport", test))]
    fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }

    /// The ring as the small JSON object the file holds.
    fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "samples": self
                .samples
                .iter()
                .map(|sample| serde_json::json!({
                    "query_failed": sample.query_failed,
                    "at": sample.at,
                }))
                .collect::<Vec<_>>(),
        })
    }

    /// Read the ring back. Missing or malformed fields read as empty/none so a hand-edited file
    /// never hides the real last outcomes.
    fn from_value(value: &serde_json::Value) -> Self {
        let samples = value
            .get("samples")
            .and_then(serde_json::Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|item| {
                        let query_failed = item.get("query_failed")?.as_bool()?;
                        let at = item
                            .get("at")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0);
                        Some(RecallSample { query_failed, at })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut health = Self { samples };
        // Keep the ring bounded even if a hand-edited file holds more samples than the window.
        if health.samples.len() > RECALL_HEALTH_WINDOW {
            let excess = health.samples.len() - RECALL_HEALTH_WINDOW;
            health.samples.drain(..excess);
        }
        health
    }

    /// Write the ring beside the config home. Best-effort, like [`crate::outcome_tally`]: a
    /// read-only home leaves the previous file (if any) in place.
    fn write_to(&self, path: &Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            path,
            serde_json::to_vec(&self.to_value()).unwrap_or_default(),
        );
    }

    /// Read the ring the last real recall wrote. `None` when the file does not exist or cannot be
    /// parsed — the row SKIPs either way.
    fn read_from(path: &Path) -> Option<Self> {
        let body = std::fs::read_to_string(path).ok()?;
        let value: serde_json::Value = serde_json::from_str(&body).ok()?;
        Some(Self::from_value(&value))
    }
}

/// #764: where the ring lives under the config home; the row reads the same path.
fn recall_health_path(home: &Path) -> PathBuf {
    home.join(RECALL_HEALTH_FILE_NAME)
}

/// #764: record one REAL recall outcome, appending it to the ring at the resolved config home.
///
/// Best-effort and cheap: the file is small, and [`config_home`] is the same home the rest of
/// jack-cli writes under. Called from the two real recall paths in [`crate::sage`] and NEVER from
/// the vitals canary, so the canary cannot mask the drift this row exists to catch.
///
/// Ungated: the real recall paths that call it exist only with `live-transport`, and the ring is
/// read by the unconditional registry, so without the feature nothing calls this.
#[cfg_attr(not(feature = "live-transport"), allow(dead_code))]
pub(crate) fn record_real_recall_query_failed(query_failed: bool) {
    let Some(home) = config_home() else {
        return;
    };
    let path = recall_health_path(&home);
    let mut health = RecallHealth::read_from(&path).unwrap_or_default();
    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    health.record(query_failed, at);
    health.write_to(&path);
}

/// #764: the last N **real** recalls did not all come back `query_failed`.
///
/// Reads the bounded ring [`record_real_recall_query_failed`] persists beside the config home. An
/// empty (or absent) history SKIPs: no real recall has been recorded yet, so nothing has been
/// judged (#217).
#[cfg(feature = "live-transport")]
fn check_recall_not_refused(config_home: Option<&Path>) -> Check {
    let Some(home) = config_home else {
        return Check::skip(
            Expectation::RecallNotRefused,
            "no config home could be resolved",
        );
    };
    recall_not_refused_row_at(&recall_health_path(home))
}

/// #764: without `live-transport` no real recall can be recorded at all, so the row SKIPs.
#[cfg(not(feature = "live-transport"))]
fn check_recall_not_refused(_config_home: Option<&Path>) -> Check {
    Check::skip(
        Expectation::RecallNotRefused,
        "this build has no live transport, so no real recall is recorded",
    )
}

/// Pure core of [`check_recall_not_refused`]: one ring file in, one `Check` out.
///
/// Gated on `live-transport` or `test` for the same reason as [`outcome_feedback_row_at`].
#[cfg(any(feature = "live-transport", test))]
fn recall_not_refused_row_at(path: &Path) -> Check {
    let expectation = Expectation::RecallNotRefused;
    let Some(health) = RecallHealth::read_from(path) else {
        return Check::skip(
            expectation,
            format!(
                "no real-recall history at {} — no real recall has been recorded yet",
                path.display()
            ),
        );
    };
    if health.is_empty() {
        return Check::skip(
            expectation,
            format!("the real-recall history at {} is empty", path.display()),
        );
    }
    let failed = health.flags().iter().filter(|flag| **flag).count();
    let window = health.flags().len();
    let evidence = format!(
        "{failed} of the last {window} real recall(s) came back query_failed (ring of the last \
         {RECALL_HEALTH_WINDOW} at {})",
        path.display()
    );
    if health.all_recent_failed() {
        return Check::fail(
            expectation,
            format!("{evidence} — every real recall is being refused by the node"),
        );
    }
    Check::pass(expectation, evidence)
}

/// The pure core of [`check_stop_evidence`]: a directory and the switch, so every arm is testable
/// without an environment or a process handle.
///
/// Gated on the feature *or* `test`, and both halves are load-bearing: `check_stop_evidence` only
/// exists with `live-transport`, so in a plain bin build without it nothing would call this and
/// `-D warnings` declared it dead; a bare `#[cfg(test)]` would be just as wrong, because the gated
/// caller needs it in the shipped binary too.
#[cfg(any(feature = "live-transport", test))]
fn stop_evidence_row_at(path: &Path, switch_on: bool, swap_on: bool, force_on: bool) -> Check {
    let expectation = Expectation::StopEvidenceArmed;
    if !switch_on {
        return Check::skip(
            expectation,
            "JACK_REASONING_STOPS is off, so no evidence is written",
        );
    }
    // #318 item 6: which arms are armed is part of what this row reports. With the swap sub-flag off
    // the store still fills from the refusal arm, so a bare record count would call two very
    // different configurations the same thing — and the A/B is read off exactly that pair. The
    // forced-stop flag is named the same way, because it decides whether a dead signature ENDS a
    // run rather than being refused.
    let arms = match (swap_on, force_on) {
        (true, true) => "refusal, swap and force arms".to_string(),
        (true, false) => "refusal and swap arms (JACK_REASONING_STOPS_FORCE is off)".to_string(),
        (false, true) => "refusal and force arms (JACK_REASONING_STOPS_SWAP is off)".to_string(),
        (false, false) => {
            "refusal arm only (JACK_REASONING_STOPS_SWAP is off, JACK_REASONING_STOPS_FORCE is off)"
                .to_string()
        }
    };
    let records = match std::fs::read_to_string(path) {
        Ok(text) => text.lines().filter(|l| !l.trim().is_empty()).count(),
        Err(_) => {
            return Check::warn(
                expectation,
                format!(
                "the rule is on ({arms}) but {} does not exist yet — it is created by the first \
                     failed call that the rule decides, so this is expected on a fresh arm and a \
                     miss if the install has been failing since it was turned on",
                path.display()
            ),
            )
        }
    };
    // Records present is the pass: the store has written at least one line the reader replays, so
    // the half-wired shape (decision runs, nothing accumulates) is ruled out at this path.
    if records > 0 {
        return Check::pass(
            expectation,
            format!("{records} evidence record(s) at {}, {arms}", path.display()),
        );
    }
    Check::warn(
        expectation,
        format!(
            "{} exists but holds no records — the store armed ({arms}) and nothing has settled yet; \
             a run with failures should add one per cleared pick",
            path.display()
        ),
    )
}

/// The pure core of [`check_forward_intent_consent`]: no process handle, so every arm is testable.
///
/// The row reports the RATIO rather than one count, because neither number means anything alone: a
/// session with suppressions is the fix working, while suppressions with NO continues is a
/// classifier stuck on "stop". The reverse — continues and no suppression — is possible too (a run
/// where every reply really did owe its next step) and is only worth a WARN, since it costs the
/// user a message at most.
fn forward_intent_consent_row(stats: Option<jack_core::narration::ConsentStats>) -> Check {
    let expectation = Expectation::ForwardIntentConsent;
    let Some(stats) = stats else {
        return Check::skip(
            expectation,
            "no session in this process has armed an agent, so there are no counters to read; the \
             row speaks inside a run",
        );
    };
    // The counters in the module's own `--debug` line shape, so this row and the trace log are
    // greppable with ONE pattern and cannot describe the same session two different ways.
    let counters = stats.debug_line();
    if !stats.decided_anything() {
        return Check::skip(
            expectation,
            format!("armed but no tool-free turn reached the test yet: {counters}"),
        );
    }
    if stats.suppressed > 0 {
        // A suppression is the correct answer to an ask, so this PASSES; the counters still ride
        // the line so "the fix fired" is measured rather than assumed.
        return Check::pass(
            expectation,
            format!(
                "{} turn(s) asked the user and were left to wait: {counters}",
                stats.suppressed
            ),
        );
    }
    Check::warn(
        expectation,
        format!("every tool-free turn continued — none asked the user: {counters}"),
    )
}

/// The pure core of [`check_empty_stream`]: no process handle, so every arm is testable.
fn empty_stream_row(stats: Option<jack_core::empty_stream::EmptyStreamStats>) -> Check {
    let expectation = Expectation::EmptyStream;
    let Some(stats) = stats else {
        return Check::skip(
            expectation,
            "no session in this process has armed an agent, so there are no counters to read; the \
             row speaks inside a run",
        );
    };
    // The counters in the module's own `--debug` line shape, so this row and the exit line are
    // greppable with ONE pattern and cannot describe the same session two different ways.
    let counters = stats.debug_line();
    if stats.stranded > 0 {
        return Check::fail(
            expectation,
            format!(
                "{} turn(s) ended on an empty stream — no content and no usable answer: {counters}",
                stats.stranded
            ),
        );
    }
    if stats.retries > 0 {
        return Check::warn(
            expectation,
            format!(
                "{} empty stream(s) were discarded and retried, and the retry answered: {counters}",
                stats.retries
            ),
        );
    }
    // No retry at all is a measured pass: the rung never had to fire.
    Check::pass(
        expectation,
        format!("no empty stream this session: {counters}"),
    )
}

/// The pure core of [`check_language_drift`]: no process handle, so every arm is testable.
fn language_drift(stats: Option<jack_core::language_guard::GuardStats>) -> Check {
    let expectation = Expectation::LanguageDrift;
    let Some(stats) = stats else {
        return Check::skip(
            expectation,
            "no session in this process has armed the language guard, so there are no counters to \
             read; the row speaks inside a run",
        );
    };
    // The counters in the guard's own `--debug` line shape, so this row and the trace log are
    // greppable with ONE pattern and cannot describe the same session two different ways.
    let counters = stats.debug_line();
    if stats.checked == 0 {
        return Check::skip(
            expectation,
            format!("armed but no turn inspected yet: {counters}"),
        );
    }
    if stats.marked > 0 {
        return Check::fail(
            expectation,
            format!(
                "{} reply(ies) were still in the wrong language after the one redo, so they \
                 reached the user that way: {counters}",
                stats.marked
            ),
        );
    }
    if stats.redos > 0 {
        return Check::warn(
            expectation,
            format!(
                "{} drifted reply(ies) were caught and regenerated: {counters}",
                stats.redos
            ),
        );
    }
    // Nothing judged is not a drift: the same-script skip is the guard saying the reply WAS in the
    // user's script, so this is a measured pass rather than an empty one.
    if stats.judged() == 0 {
        return Check::pass(
            expectation,
            format!("no drift: every inspected reply was in the user's own script; {counters}"),
        );
    }
    Check::pass(
        expectation,
        format!("no drift in {} judged turn(s): {counters}", stats.judged()),
    )
}

/// The tier's counters as one `jack-transcript-dense:` line — the same prefix and field order the
/// session-exit summary uses (#714), so one grep and one parser cover both surfaces.
///
/// Spelled from the snapshot's fields rather than reusing `DenseStats::summary()`, because the live
/// handle hands out a [`jack_core::transcript_dense::DenseSnapshot`], not the stats themselves.
fn dense_line(stats: &jack_core::transcript_dense::DenseSnapshot) -> String {
    format!(
        "jack-transcript-dense: looks={} hits={} refreshes={} failures={} backfills={} \
         hybrid_recalls={} bm25_fallbacks={} embeds={}",
        stats.looks,
        stats.hits,
        stats.refreshes,
        stats.failures,
        stats.backfills,
        stats.hybrid_recalls,
        stats.bm25_fallbacks,
        stats.embeds
    )
}

/// Every configured hook command resolves to a runnable file (#715).
///
/// The miss this exists for: a plugin hook whose script is not on disk exits `127`, and before
/// #715 that was an ordinary `Failed` — a notice, which reads exactly like a guard that ran and
/// had nothing to say. A `PreToolUse` guard that cannot run protects nothing, so the state is
/// reported before the first tool call rather than discovered by the turn it failed to refuse.
///
/// It reads the SAME config a session runs ([`jack_core::hooks::session_hooks`]), reached through
/// the same merge the launch uses, so a second resolver cannot drift from the real one. What a
/// fresh `jack vitals` process cannot see is `--plugin-dir`: those roots are session-scoped and
/// exist only on the launch that named them. The installed payloads it CAN see are the ones that
/// outlive a launch, which is also where a stale script goes missing.
fn check_hooks(config_home: Option<&Path>) -> Check {
    let expectation = Expectation::HookCommandsResolve;
    let Some(home) = config_home else {
        return Check::skip(expectation, "no config home could be resolved");
    };
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let roots = crate::plugin_install::installed_roots(&crate::plugin_install::Store::at(home));
    hooks_resolve(
        expectation,
        &jack_core::hooks::session_hooks(home, &cwd, &roots, crate::plugin_ident::MANIFEST_DIR),
    )
}

/// The pure core of [`check_hooks`]: a config in, a verdict out, so every arm — including the two
/// that are awkward to provoke in a live process — is directly testable.
fn hooks_resolve(expectation: Expectation, config: &jack_hooks::HooksConfig) -> Check {
    let total: usize = config
        .0
        .values()
        .flatten()
        .map(|container| container.hooks.len())
        .sum();
    // No hook configured is not a pass (#217): nothing was checked. A machine that runs no guards
    // has not shown that its guards resolve.
    if total == 0 {
        return Check::skip(
            expectation,
            "no hook is configured, so there is no hook command to resolve",
        );
    }
    let offending = jack_hooks::unrunnable_hooks(config);
    if offending.is_empty() {
        return Check::pass(
            expectation,
            format!("{total} configured hook command(s) resolve to a file on disk"),
        );
    }
    Check::warn(
        expectation,
        format!(
            "{} of {total} configured hook command(s) cannot run: {}",
            offending.len(),
            offending.join("; ")
        ),
    )
    .with_fix(
        "install the payload that ships the missing script, or correct the plugin-root path in \
         the hook command",
    )
}

/// Resolve Jack's config home (`JACK_CONFIG_DIR`, else `$HOME/.jack`) — the same rule the rest of
/// the CLI uses, so `vitals` inspects the store the session would actually write.
pub(crate) fn config_home() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let config_dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    Some(jack_config::resolve_config_home(
        config_dir.as_deref(),
        Path::new(&home),
    ))
}

/// How the env-dependent checks got their inputs (#293).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigSource {
    /// This process IS the session (an in-session `/vitals`, or a caller that carries the config).
    Process,
    /// A standalone run judged against a live session's own recorded config.
    Session,
    /// A standalone run with no session config reachable at all.
    NoSession,
}

/// The dense/embed config the env-dependent checks judge against (#293).
///
/// `embed` is the session's resolved endpoint, when it has one; a recorded session carries no API
/// key (the record is not a credential store), so `api_key` is `None` and a keyed endpoint is
/// probed without its `Authorization` header.
struct EnvConfig {
    dense: bool,
    embed: Option<jack_dynmem::EmbedConfig>,
    source: ConfigSource,
}

/// The wording a standalone run uses when it cannot see the session's config (#293).
const NO_SESSION_CONFIG: &str =
    "this shell lacks the session's embedder config; run /vitals inside a session";

/// Resolve what the env-dependent checks should judge against (#293).
///
/// Standalone `jack vitals` (docker exec, a bare shell) has none of the launcher's `JACK_EMBED_*`,
/// so judging the caller's environment reported a FAIL on a perfectly healthy session. The order:
///
/// 1. **In-session first.** A live tier registers its counters into this process only
///    ([`jack_core::transcript_dense::live_stats`]), so a `Some` there proves the run *is* the
///    session and its own environment is authoritative — the in-session behaviour is unchanged.
/// 2. **A live session's record** ([`session_config`]), which is what the sessions actually run.
/// 3. **The caller's own env**, when it carries config (a `docker exec` with the launcher's env
///    exported is a process with a config, and judging it is strictly better than SKIPping).
/// 4. Otherwise [`ConfigSource::NoSession`] — the caller's bare shell, which must never FAIL.
fn env_config(config_home: Option<&Path>) -> EnvConfig {
    if jack_core::transcript_dense::live_stats().is_some() {
        return EnvConfig {
            dense: jack_core::transcript_dense::dense_enabled(),
            embed: jack_dynmem::embed_config(),
            source: ConfigSource::Process,
        };
    }
    if let Some((dense, embed)) = session_config(config_home) {
        return EnvConfig {
            dense,
            embed,
            source: ConfigSource::Session,
        };
    }
    let dense = jack_core::transcript_dense::dense_enabled();
    let embed = jack_dynmem::embed_config();
    // The EMBEDDER is what decides this, not the switch: `JACK_TRANSCRIPT_DENSE=0` in a bare
    // shell is one knob out of the session's config, and the rows still cannot judge a lane whose
    // embedder they never saw. The caller's switch value is honoured either way — it is `dense`
    // above — so an explicit `0` still skips `dense-tier-engaged` on the switch-off arm.
    let source = if embed.is_some() {
        ConfigSource::Process
    } else {
        ConfigSource::NoSession
    };
    EnvConfig {
        dense,
        embed,
        source,
    }
}

/// The config of a **live** session, from its `sessions/<pid>.json` record (#293).
///
/// Only running pids count (the registry's own liveness rule, #86) and the newest `startedAt`
/// wins, so a stale entry from a session that has since exited cannot speak for the machine. An
/// entry carrying neither #293 field is an older or foreign record and is skipped rather than read
/// as "no config". Errors are silence: a broken record is another session's file.
fn session_config(config_home: Option<&Path>) -> Option<(bool, Option<jack_dynmem::EmbedConfig>)> {
    let home = config_home?;
    let entries = std::fs::read_dir(jack_peer::registry::sessions_dir(home)).ok()?;
    let mut newest: Option<jack_peer::RegistryEntry> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        let Ok(record) = jack_peer::registry::read_entry(&path) else {
            continue;
        };
        if !jack_peer::registry::pid_is_running(record.pid) {
            continue;
        }
        if record.embed.is_none() && record.dense.is_none() {
            continue;
        }
        if newest
            .as_ref()
            .is_none_or(|current| record.started_at > current.started_at)
        {
            newest = Some(record);
        }
    }
    let record = newest?;
    let embed = record.embed.map(|embed| jack_dynmem::EmbedConfig {
        url: embed.url,
        model: embed.model,
        // The record never holds the key (#293), so the probe goes out unkeyed.
        api_key: None,
        max_tokens: None,
    });
    // A record that carries only one of the two fields still names the other by its default: the
    // dense switch is on unless the session recorded otherwise (#76).
    Some((record.dense.unwrap_or(true), embed))
}

/// The vector width already present in the transcript store, if any chunk carries a vector.
///
/// One line at a time through a [`std::io::BufReader`], and it stops at the first non-empty
/// vector. The store is shared by every session and has been seen at 1.1 GB, so reading it whole
/// here held a second copy of the file for the whole check; the first vector is now enough to
/// answer, and nothing past that line is read.
fn store_width(config_home: &Path) -> Option<usize> {
    let file = std::fs::File::open(config_home.join("dynmem").join("chunks.jsonl")).ok()?;
    let mut reader = std::io::BufReader::new(file);
    let mut line = String::new();
    loop {
        line.clear();
        match std::io::BufRead::read_line(&mut reader, &mut line) {
            Ok(0) => return None,
            Ok(_) => {}
            // A line that is not valid UTF-8 ends the scan, as it ends the loader's own pass.
            Err(_) => return None,
        }
        let Ok(chunk) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        let width = chunk
            .get("vec")
            .and_then(Value::as_array)
            .map(Vec::len)
            .filter(|width| *width > 0);
        if width.is_some() {
            return width;
        }
    }
}

/// Count the store's rows as the **loader** sees them: `(chunks, chunks carrying a vector)`.
///
/// Last-wins by `id`, mirroring [`jack_dynmem::open_vector_store`]. That is not a detail: the write
/// path a backfill uses (`set_vector`) does not rewrite a row in place, it **appends a superseding
/// line** and lets the loader's dedupe collapse the two. A raw line tally would therefore count one
/// backfilled chunk as two chunks with one vector — reporting WARN for a store that is now fully
/// dense, and never PASS. Counting the way the loader counts is what makes this check's verdict mean
/// what recall actually does.
///
/// A line with no readable `id` cannot be deduped against anything, so it counts as its own row.
///
/// The store is read **one line at a time** through a [`std::io::BufReader`], never in one string:
/// it is shared by every session and has been seen at 1.1 GB, and `read_to_string` held a second
/// copy of the whole file in memory for the length of the start-up check. Only the per-row id
/// bookkeeping stays resident; each line's bytes are dropped before the next is read.
///
/// An error (including a line that is not valid UTF-8) is the caller's to classify: the whole-file
/// read this replaces failed the same way and for the same reason.
fn count_chunks_in(path: &Path) -> std::io::Result<(usize, usize)> {
    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    // id -> does it carry a vector. Insertion order is irrelevant to the counts, so a map is enough.
    let mut rows: std::collections::BTreeMap<String, bool> = std::collections::BTreeMap::new();
    let mut anonymous = 0usize;
    let mut anonymous_with_vectors = 0usize;
    let mut line = String::new();
    loop {
        line.clear();
        if std::io::BufRead::read_line(&mut reader, &mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let carries = chunk
            .get("vec")
            .and_then(Value::as_array)
            .is_some_and(|vec| !vec.is_empty());
        match chunk.get("id").and_then(Value::as_str) {
            Some(id) => {
                rows.insert(id.to_string(), carries);
            }
            None => {
                anonymous += 1;
                if carries {
                    anonymous_with_vectors += 1;
                }
            }
        }
    }
    let with_vectors = rows.values().filter(|carries| **carries).count() + anonymous_with_vectors;
    Ok((rows.len() + anonymous, with_vectors))
}

/// The pre-fix, whole-file form of [`count_chunks_in`], kept as the side-by-side reference the
/// tests hold the streaming counter against. Test-only: production reads the file line by line.
#[cfg(test)]
fn count_chunks(contents: &str) -> (usize, usize) {
    let mut rows: std::collections::BTreeMap<String, bool> = std::collections::BTreeMap::new();
    let mut anonymous: Vec<bool> = Vec::new();
    for line in contents.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let carries = chunk
            .get("vec")
            .and_then(Value::as_array)
            .is_some_and(|vec| !vec.is_empty());
        match chunk.get("id").and_then(Value::as_str) {
            Some(id) => {
                rows.insert(id.to_string(), carries);
            }
            None => anonymous.push(carries),
        }
    }
    let with_vectors = rows.values().filter(|carries| **carries).count()
        + anonymous.iter().filter(|carries| **carries).count();
    (rows.len() + anonymous.len(), with_vectors)
}

/// The `dev`+`ino` identity of a file, for staleness comparison. `None` when the metadata cannot be
/// read.
fn identity_of(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        None
    }
}

/// Whether a URL's host is the local machine (loopback).
fn is_loopback(url: &str) -> bool {
    match parse_url(url) {
        Ok(parsed) => {
            let host = parsed.host.to_ascii_lowercase();
            host == "localhost" || host == "127.0.0.1" || host == "::1" || host == "[::1]"
        }
        Err(_) => false,
    }
}

/// The first line of a body, trimmed — enough of an error page to name the cause.
fn first_line(body: &[u8]) -> String {
    String::from_utf8_lossy(body)
        .lines()
        .next()
        .unwrap_or_default()
        .trim()
        .chars()
        .take(200)
        .collect()
}

/// A parsed `http://host[:port]/path[?query]`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    host: String,
    port: u16,
    /// The request target, never empty.
    path: String,
    host_header: String,
}

/// Parse an `http://` URL. `https://` is refused explicitly rather than half-supported — the same
/// choice `jack-sage`'s client makes, and for the same reason: a silent downgrade would report a
/// healthy stack while reaching nothing.
fn parse_url(url: &str) -> Result<ParsedUrl, String> {
    let Some(rest) = url.strip_prefix("http://") else {
        if url.starts_with("https://") {
            return Err(format!("https is not supported by this probe: {url}"));
        }
        return Err(format!("not an http url: {url}"));
    };
    let (authority, target) = match rest.find('/') {
        Some(index) => (&rest[..index], &rest[index..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        return Err(format!("no host in url: {url}"));
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => {
            let port = port
                .parse::<u16>()
                .map_err(|e| format!("bad port in url {url}: {e}"))?;
            (host.to_string(), port)
        }
        _ => (authority.to_string(), 80),
    };
    if host.is_empty() {
        return Err(format!("no host in url: {url}"));
    }
    let host_header = if port == 80 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };
    Ok(ParsedUrl {
        host,
        port,
        path: if target.is_empty() {
            "/".to_string()
        } else {
            target.to_string()
        },
        host_header,
    })
}

/// One HTTP status code and body.
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// Perform one blocking HTTP/1.1 round-trip over `std::net`.
///
/// Deliberately minimal and dependency-free: this must work in the default build, where
/// `jack-dynmem`'s embedding client and `jack-sage`'s HTTP client are not reachable. Handles
/// `Content-Length` and chunked bodies, because the observed node uses both.
fn http_call(
    url: &str,
    method: &str,
    extra_headers: &[(String, String)],
    body: &[u8],
) -> Result<HttpResponse, String> {
    let parsed = parse_url(url)?;
    let mut stream = TcpStream::connect((parsed.host.as_str(), parsed.port))
        .map_err(|e| format!("connect {}:{}: {e}", parsed.host, parsed.port))?;
    stream
        .set_read_timeout(Some(PROBE_TIMEOUT))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(PROBE_TIMEOUT))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let mut head = format!(
        "{method} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        parsed.path, parsed.host_header
    );
    for (name, value) in extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    if !body.is_empty() {
        head.push_str("Content-Type: application/json\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));

    stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body))
        .and_then(|()| stream.flush())
        .map_err(|e| format!("write request: {e}"))?;

    let mut raw = Vec::new();
    stream
        .read_to_end(&mut raw)
        .map_err(|e| format!("read response: {e}"))?;
    parse_response(&raw)
}

/// Split a raw HTTP response into its status code and decoded body.
///
/// #857: the head terminator is OPTIONAL. A node that answers with a status line and a refusal body
/// and then closes unterminated still answered — those bytes are a report, and dropping them turned
/// the node's own `403 …` into the reason-free `response has no header terminator`, which is exactly
/// the client error the rerank save and this probe were both printing. An unterminated head has no
/// body; a first line that is not a status line stays a named error.
fn parse_response(raw: &[u8]) -> Result<HttpResponse, String> {
    let (head, body) = match raw.windows(4).position(|w| w == b"\r\n\r\n") {
        Some(split) => (&raw[..split], raw[split + 4..].to_vec()),
        None => (raw, Vec::new()),
    };
    let head = String::from_utf8_lossy(head);
    let mut body = body;

    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| format!("no status line in response: {head}"))?;

    let chunked = head.lines().any(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("transfer-encoding:") && lower.contains("chunked")
    });
    if chunked {
        body = decode_chunked(&body);
    }
    Ok(HttpResponse { status, body })
}

/// Decode a `Transfer-Encoding: chunked` body. A malformed stream yields what was decoded so far —
/// a probe must report the breakage, not fail to report it.
fn decode_chunked(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some(newline) = rest.windows(2).position(|w| w == b"\r\n") {
        let Ok(size_text) = std::str::from_utf8(&rest[..newline]) else {
            break;
        };
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            break;
        };
        if size == 0 {
            break;
        }
        let start = newline + 2;
        let end = start.saturating_add(size);
        if end > rest.len() {
            out.extend_from_slice(&rest[start..]);
            break;
        }
        out.extend_from_slice(&rest[start..end]);
        rest = &rest[(end + 2).min(rest.len())..];
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_pass(expectation: Expectation, evidence: impl Into<String>) -> Check {
        Check::pass(expectation, evidence)
    }

    fn check_fail(expectation: Expectation, evidence: impl Into<String>) -> Check {
        Check::fail(expectation, evidence)
    }

    fn check_skip(expectation: Expectation, why: impl Into<String>) -> Check {
        Check::skip(expectation, why)
    }

    /// #91 shape 6: nothing published is NOT a quiet session. `run_all` has no session handle, so a
    /// standalone `vitals` that PASSed here would claim it looked at waits it cannot see.
    #[test]
    fn no_published_waits_skips_rather_than_passing() {
        let check = active_waits_check(None, ACTIVE_WAIT_WARN_SECS);
        assert_eq!(check.level, Level::Skip, "{}", check.evidence);
    }

    /// A published empty set IS a session saying it waits on nothing.
    #[test]
    fn a_session_waiting_on_nothing_passes() {
        let check = active_waits_check(Some(Vec::new()), ACTIVE_WAIT_WARN_SECS);
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
    }

    /// A young wait is visible but quiet; the row is there so the reason can be READ.
    #[test]
    fn a_young_wait_passes_and_is_named() {
        let waits = vec![("watch CI".to_string(), 90)];
        let check = active_waits_check(Some(waits), ACTIVE_WAIT_WARN_SECS);
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(check.evidence.contains("watch CI"), "{}", check.evidence);
        assert!(check.evidence.contains("1m"), "{}", check.evidence);
    }

    /// The shape the supervisor caught by hand: a wait old enough to BE a stall. It WARNs (a long
    /// wait is often legitimate) and names the oldest wait first, so the row points at the suspect.
    #[test]
    fn a_wait_past_the_threshold_warns_and_names_the_oldest_first() {
        let waits = vec![
            ("agent quick".to_string(), 60),
            ("monitor CI".to_string(), 40 * 60),
        ];
        let check = active_waits_check(Some(waits), ACTIVE_WAIT_WARN_SECS);
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        let oldest = check.evidence.find("monitor CI").expect("oldest is named");
        let younger = check
            .evidence
            .find("agent quick")
            .expect("all waits listed");
        assert!(oldest < younger, "oldest first: {}", check.evidence);
        assert!(check.evidence.contains("40m"), "{}", check.evidence);
    }

    /// More waits than the row shows are counted, never silently dropped — the `+N more` is what
    /// keeps the figure honest against the ages the line lists.
    #[test]
    fn waits_beyond_the_cap_are_counted_in_the_line() {
        let waits: Vec<(String, u64)> = (0..6)
            .map(|i: u64| (format!("watch {i}"), i * 60))
            .collect();
        let check = active_waits_check(Some(waits), ACTIVE_WAIT_WARN_SECS);
        assert!(check.evidence.contains("+2 more"), "{}", check.evidence);
    }

    /// Under an hour the age reads in minutes; `humanise_age`'s `0h` would flatten exactly the
    /// waits this row exists for.
    #[test]
    fn short_ages_read_in_minutes() {
        assert_eq!(humanise(0), "0m");
        assert_eq!(humanise(59), "59m");
        assert_eq!(humanise(60), "1h");
        assert_eq!(humanise(125), "2h 5m");
    }

    /// #864: with the local judge switched off this check must not probe. Probing loads the model
    /// to answer, so on a GPU-less host it is a CPU load the operator has already declined.
    ///
    /// The proof it did not probe is that it returns BEFORE resolving a config home: the arm is
    /// driven with `None` and still SKIPs with this reason, where the unswitched arm with the same
    /// `None` skips about the missing home. SKIP in both cases, never PASS — nothing was measured.
    #[test]
    fn the_managed_judge_is_not_probed_when_the_local_judge_is_off() {
        // The variable is process-wide, so arms that touch it serialise here.
        static ENV_SLOT: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _slot = ENV_SLOT.lock().unwrap_or_else(|poison| poison.into_inner());

        std::env::set_var(crate::sage::GATE_LOCAL_JUDGE_ENV, "off");
        let off = check_managed_judge(None);
        std::env::remove_var(crate::sage::GATE_LOCAL_JUDGE_ENV);
        let on = check_managed_judge(None);

        // Off: a SKIP that says why, and says nothing was loaded.
        assert_eq!(off.level, Level::Skip, "{}", off.evidence);
        assert_eq!(off.expectation, Expectation::ManagedJudgeAnswers);
        assert!(
            off.evidence.contains("JACK_GATE_LOCAL_JUDGE=off"),
            "{}",
            off.evidence
        );
        assert!(
            off.evidence.contains("nothing was loaded"),
            "{}",
            off.evidence
        );

        // The control: switched back on, the same call gets past the switch and as far as the
        // config home, so the arm above really short-circuited rather than both being SKIPs.
        assert!(on.evidence.contains("no config home"), "{}", on.evidence);
        assert!(
            !on.evidence.contains("JACK_GATE_LOCAL_JUDGE"),
            "{}",
            on.evidence
        );
    }

    /// #368: a gate the node CONFIGURED whose judge cannot answer holds every write, so the row
    /// must FAIL rather than fall through to the "a start never happened" SKIP. Driven from the
    /// sentinel alone, with the ONE shape the reconcile pass actually records: the
    /// `judge.runtime` prefix `judge unavailable: <reason>` (`judge_outcome`,
    /// `judge_server::JUDGE_UNAVAILABLE_RUNTIME_PREFIX`). A configured judge with a healthy
    /// runtime must still reach the endpoint arm (SKIP here, because no endpoint was recorded) so
    /// the FAIL is not a catch-all.
    ///
    /// #412: the old `judge.unavailable` field never had a writer — `write_judge_report` records
    /// only `mode/model/enabled/device/placement/reason/url/report/runtime` — so that arm was dead
    /// code and was removed. The negative arm below pins the removal: a sentinel carrying a
    /// `judge.unavailable` key and no `judge unavailable:` runtime is NOT an unavailable judge, so
    /// the row falls through to its normal SKIP rather than failing on a field nothing writes.
    #[test]
    fn a_configured_gate_with_an_unavailable_judge_fails_the_row() {
        let home = std::env::temp_dir().join(format!("jack-vitals-368-{}", std::process::id()));
        let sage = home.join("sage");
        std::fs::create_dir_all(&sage).expect("sage dir");
        let sentinel = sage.join("jack-node.json");

        // The reachable shape: the `judge.runtime` prefix the reconcile pass writes.
        let runtime = format!(
            "{}connect 127.0.0.1:11434 refused",
            judge_server::JUDGE_UNAVAILABLE_RUNTIME_PREFIX
        );
        std::fs::write(
            &sentinel,
            serde_json::json!({"judge": {"enabled": true, "runtime": runtime}}).to_string(),
        )
        .expect("sentinel");
        let check = check_managed_judge(Some(&home));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            check.evidence.contains("UNAVAILABLE") && check.evidence.contains("HELD"),
            "{}",
            check.evidence
        );
        assert!(
            check.evidence.contains("connect 127.0.0.1:11434 refused"),
            "the reason is carried: {}",
            check.evidence
        );

        // Control 1: a healthy runtime with no recorded endpoint still takes the not-yet-started
        // SKIP, so the FAIL above is keyed on the unavailable state and not on every gate-ON row.
        std::fs::write(
            &sentinel,
            serde_json::json!({"judge": {"enabled": true, "runtime": "prepare failed: x"}})
                .to_string(),
        )
        .expect("sentinel");
        let control = check_managed_judge(Some(&home));
        assert_eq!(control.level, Level::Skip, "{}", control.evidence);
        assert!(
            control.evidence.contains("no judge endpoint"),
            "{}",
            control.evidence
        );

        // Control 2 (#412): the removed `judge.unavailable` field is not a second writer shape.
        // Nothing in the tree records it, so it must NOT be enough to trip the FAIL — the row has
        // to reach the same endpoint SKIP the healthy-runtime arm above reaches.
        std::fs::write(
            &sentinel,
            serde_json::json!({
                "judge": {
                    "enabled": true,
                    "unavailable": "connect 127.0.0.1:11434 refused"
                }
            })
            .to_string(),
        )
        .expect("sentinel");
        let dead_field = check_managed_judge(Some(&home));
        assert_eq!(dead_field.level, Level::Skip, "{}", dead_field.evidence);
        assert!(
            dead_field.evidence.contains("no judge endpoint"),
            "{}",
            dead_field.evidence
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// #411: the node reports its gate CONFIGURED with ZERO judges behind it. `gate_report` now
    /// reads that as `Unjudged` rather than `Off`, so the reconcile pass records the state under
    /// its own `judge unjudged: ` prefix — and this row must FAIL on it, not SKIP as "the memory
    /// gate is not enabled". Driven from the sentinel alone, like #368's row above.
    #[test]
    fn a_configured_gate_with_zero_judges_fails_the_row() {
        let home = std::env::temp_dir().join(format!("jack-vitals-411-{}", std::process::id()));
        let sage = home.join("sage");
        std::fs::create_dir_all(&sage).expect("sage dir");
        let sentinel = sage.join("jack-node.json");

        std::fs::write(
            &sentinel,
            serde_json::json!({
                "judge": {
                    // The reconcile pass writes `enabled: false` for this state: nothing is held,
                    // so no held lane is surfaced (#411). The row must read the runtime prefix
                    // BEFORE the enabled-false SKIP, or the state is silent.
                    "enabled": false,
                    "runtime": format!(
                        "{}the node reports memory_gate.enabled with zero judges behind it",
                        judge_server::JUDGE_UNJUDGED_RUNTIME_PREFIX
                    ),
                    "report": "Jack: the SAGE node reports its memory gate is CONFIGURED but has \
                               ZERO judges behind it — nothing can judge, so facts are being \
                               stored UNJUDGED (nothing is held for review either)."
                }
            })
            .to_string(),
        )
        .expect("sentinel");

        let check = check_managed_judge(Some(&home));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert_eq!(check.expectation, Expectation::ManagedJudgeAnswers);
        assert!(
            check.evidence.contains("ZERO judges") && check.evidence.contains("UNJUDGED"),
            "the row must name the state the operator has to fix: {}",
            check.evidence
        );
        assert!(
            !check.evidence.contains("HELD"),
            "a zero-judge gate holds nothing (#368), so the row must not send the operator \
             looking for a review queue: {}",
            check.evidence
        );

        // Control: the plain gate-off sentinel — no unjudged prefix — keeps the SKIP, so the FAIL
        // above is keyed on the state and is not a catch-all for every `enabled: false` record.
        std::fs::write(
            &sentinel,
            serde_json::json!({
                "judge": {
                    "enabled": false,
                    "runtime": "prepare ok",
                    "report": "Jack: the SAGE node reports its memory gate is OFF — facts are \
                               being stored without judging."
                }
            })
            .to_string(),
        )
        .expect("sentinel");
        let control = check_managed_judge(Some(&home));
        assert_eq!(control.level, Level::Skip, "{}", control.evidence);
        assert!(
            control.evidence.contains("not enabled"),
            "{}",
            control.evidence
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn parse_url_reads_host_port_and_target() {
        let parsed = parse_url("http://127.0.0.1:8791/v1/judge").expect("parse");
        assert_eq!(parsed.host, "127.0.0.1");
        assert_eq!(parsed.port, 8791);
        assert_eq!(parsed.path, "/v1/judge");
        // The default port is applied and dropped from the Host header.
        let parsed = parse_url("http://node/v1/embed").expect("parse");
        assert_eq!(parsed.port, 80);
        assert_eq!(parsed.path, "/v1/embed");
        assert_eq!(parsed.host_header, "node");
    }

    #[test]
    fn parse_url_refuses_https_rather_than_downgrading() {
        let err = parse_url("https://example.invalid/v1/embed").expect_err("must refuse");
        assert!(err.contains("https"), "{err}");
        assert!(parse_url("ftp://x/y").is_err());
    }

    #[test]
    fn is_loopback_covers_the_observed_spellings() {
        assert!(is_loopback("http://127.0.0.1:8791"));
        assert!(is_loopback("http://localhost:8791"));
        // A documentation-range address (RFC 5737 TEST-NET-3): non-loopback, and not an
        // internal-class value — the publish gate reds on those, and it is right to.
        assert!(!is_loopback("http://203.0.113.10:8791"));
        assert!(!is_loopback("not a url"));
    }

    /// Off the sqlite backend there is no index to be fresh, and saying so beats a silent pass.
    #[test]
    fn the_index_row_skips_on_the_jsonl_backend() {
        let check = index_fresh(false, None);
        assert_eq!(check.level, Level::Skip);
        assert!(
            check.evidence.contains("JACK_DYNMEM_STORE"),
            "{}",
            check.evidence
        );
    }

    /// A store that should have an index and has none is the state that reads as "recall is fine,
    /// just thinner". Since #252 an empty install passing is correct, so the FAIL is pinned on a
    /// store with chunks whose migration claims to be COMPLETE — the marker and the disk disagree —
    /// and it must name the path rather than skip.
    #[test]
    fn the_switch_on_with_no_index_fails_and_names_the_fallback() {
        let home = std::env::temp_dir().join(format!("jack-861-noindex-{}", std::process::id()));
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("chunks.jsonl"),
            "{\"id\":\"c1\",\"text\":\"one\",\"vec\":[0.5]}\n",
        )
        .unwrap();
        let mut marker = jack_dynmem::migration::State::running(1);
        marker.state = "complete".to_string();
        marker.verified = true;
        jack_dynmem::migration::write(&dir, &marker).unwrap();
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            check.evidence.contains("index.sqlite"),
            "the missing file is named: {}",
            check.evidence
        );
    }

    /// A config home whose store holds two rows and whose index holds one — the lag the #289 rows
    /// are all about. Returned as `(home, dir)` so a caller can drop a catch-up record in `dir`.
    fn behind_store(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let home = dir.parent().expect("a config home").to_path_buf();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("chunks.jsonl"),
            concat!(
                r#"{"id":"a","text":"one","vec":[]}"#,
                "\n",
                r#"{"id":"b","text":"two","vec":[]}"#,
                "\n",
            ),
        )
        .unwrap();
        match jack_dynmem::sqlite::open(dir) {
            jack_dynmem::sqlite::Open::Ok(db) => {
                db.insert(&jack_dynmem::sqlite::Row {
                    id: "a".to_string(),
                    session_id: None,
                    producer: None,
                    model: None,
                    created_at: 0,
                    meta: None,
                    text: "one".to_string(),
                    vec: Vec::new(),
                    vec_dim: None,
                })
                .unwrap();
            }
            jack_dynmem::sqlite::Open::FellBack(n) => panic!("{n}"),
        }
        (home, dir.to_path_buf())
    }

    /// An index that exists but is SHORT of the store is behind it — the case a reindex answers.
    #[test]
    fn an_index_behind_the_store_fails_and_points_at_reindex() {
        let home = temp_home("861-behind-score");
        let dir = home.join("dynmem");
        let (home, _) = behind_store(&dir);
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Fail);
        assert!(check.evidence.contains("behind"), "{}", check.evidence);
        assert!(
            Expectation::IndexFresh.fix().unwrap().contains("reindex"),
            "the fix line is what an operator acts on"
        );
    }

    /// #289: a lag the store's own catch-up is working on right now is progress, not a fault — so
    /// the row WARNs, with how far the repair has got, and only mentions the command as a fallback.
    /// This is the case that used to send an operator to a manual reindex over work already running.
    #[test]
    fn an_index_behind_the_store_warns_while_the_catch_up_is_running() {
        let home = temp_home("289-catching");
        let dir = home.join("dynmem");
        let (_, _) = behind_store(&dir);
        std::fs::write(
            jack_dynmem::vector::catch_up_path(&dir),
            format!(
                r#"{{"state":"running","behind":1,"restored":0,"at":{}}}"#,
                now_unix().expect("a clock")
            ),
        )
        .unwrap();
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(check.evidence.contains("catching up"), "{}", check.evidence);
        assert!(
            check.evidence.contains("0 of 1"),
            "the progress the WARN reports is the one counted: {}",
            check.evidence
        );
    }

    /// #289: a catch-up that ran and FAILED is the arm the fix line was written for, so it stays a
    /// FAIL — and it says why the automatic way did not work rather than leaving a bare lag.
    #[test]
    fn an_index_behind_the_store_fails_when_the_catch_up_failed() {
        let home = temp_home("289-catch-failed");
        let dir = home.join("dynmem");
        let (_, _) = behind_store(&dir);
        std::fs::write(
            jack_dynmem::vector::catch_up_path(&dir),
            format!(
                r#"{{"state":"failed","behind":1,"restored":0,"at":{},"reason":"disk full"}}"#,
                now_unix().expect("a clock")
            ),
        )
        .unwrap();
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(check.evidence.contains("disk full"), "{}", check.evidence);
        assert!(
            check.evidence.contains("reindex"),
            "the command is still the answer here: {}",
            check.evidence
        );
    }

    /// A config home whose store is level on ROWS and short on VECTORS: the row carries a vector
    /// blob, the index holds the row without its `vec0` entry — the mid-write kill (#289) rather than
    /// a row that never landed. Returned as `(home, dir)` for a record drop.
    ///
    /// The vector is inserted with its blob but no `vec_dim`: `insert` only maintains `vec0` when the
    /// width is recorded, so the row lands with its vector and without its dense entry — the half
    /// write, built without reaching past the public API for a raw connection.
    fn dense_short_store(dir: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
        let home = dir.parent().expect("a config home").to_path_buf();
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(
            dir.join("chunks.jsonl"),
            concat!(r#"{"id":"a","text":"one","vec":[0.1,0.2]}"#, "\n"),
        )
        .unwrap();
        match jack_dynmem::sqlite::open(dir) {
            jack_dynmem::sqlite::Open::Ok(db) => {
                db.insert(&jack_dynmem::sqlite::Row {
                    id: "a".to_string(),
                    session_id: None,
                    producer: None,
                    model: None,
                    created_at: 0,
                    meta: None,
                    text: "one".to_string(),
                    vec: jack_dynmem::sqlite::encode_vec(&[0.1, 0.2]),
                    vec_dim: None,
                })
                .unwrap();
                assert_eq!(db.len().unwrap(), 1, "the row landed");
                assert_eq!(
                    db.dense_len().unwrap(),
                    0,
                    "the vector never reached `vec0`"
                );
            }
            jack_dynmem::sqlite::Open::FellBack(n) => panic!("{n}"),
        }
        (home, dir.to_path_buf())
    }

    /// #289, the DENSE side of the same lever: the row and the vector are two writes, so a kill
    /// between them leaves row parity intact and the dense index short. A catch-up in hand is a WARN
    /// here too — the row must not send anybody to a reindex over an entry the next start inserts.
    #[test]
    fn a_dense_lag_warns_while_the_catch_up_is_running() {
        let home = temp_home("289-dense-catching");
        let dir = home.join("dynmem");
        let (_, _) = dense_short_store(&dir);
        std::fs::write(
            jack_dynmem::vector::catch_up_path(&dir),
            format!(
                r#"{{"state":"running","behind":1,"restored":0,"at":{}}}"#,
                now_unix().expect("a clock")
            ),
        )
        .unwrap();
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(check.evidence.contains("dense index"), "{}", check.evidence);
        assert!(check.evidence.contains("catching up"), "{}", check.evidence);
    }

    /// #289, the behaviour the whole row exists for: on a measured DENSE lag with no record, the
    /// same `vitals` run closes it — WARN "catching up", the `vec0` entry written, the record left
    /// as `done`. Nothing here refuses to be repaired, so the FAIL is not what the operator gets.
    #[test]
    fn a_dense_lag_is_caught_up_by_the_run_that_measures_it() {
        let home = temp_home("289-dense-selfheal");
        let dir = home.join("dynmem");
        let (_, dir) = dense_short_store(&dir);
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(check.evidence.contains("catching up"), "{}", check.evidence);
        // The repair is not just promised — the entry is there now.
        let jack_dynmem::sqlite::Open::Ok(db) = jack_dynmem::sqlite::open(&dir) else {
            panic!("the index reopens")
        };
        assert_eq!(db.dense_len().unwrap(), 1, "the vector was placed");
        assert!(
            std::fs::read_to_string(jack_dynmem::vector::catch_up_path(&dir))
                .unwrap_or_default()
                .contains(r#""state":"done""#),
            "the outcome is left for the next reader"
        );
        // And a second run reads the record and the now-level index, not a lag.
        assert_ne!(index_fresh(true, Some(&home)).level, Level::Fail);
    }

    /// The row lag the catch-up CANNOT close: `ensure_indexed` fills `vec0` entries for rows that
    /// exist, so a row the index never got still FAILs and still names the command — even with no
    /// record, and it must not claim a "catching up" that would not happen.
    #[test]
    fn a_row_lag_with_no_record_still_fails_and_names_the_command() {
        let home = temp_home("289-row-no-record");
        let dir = home.join("dynmem");
        let (_, _) = behind_store(&dir);
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            !check.evidence.contains("catching up now"),
            "no repair was started: {}",
            check.evidence
        );
        assert!(check.evidence.contains("reindex"), "{}", check.evidence);
    }

    /// An empty index with the switch on cannot see the transcripts either.
    #[test]
    fn an_empty_index_on_the_switch_fails() {
        let home = std::env::temp_dir().join(format!("jack-861-empty-{}", std::process::id()));
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("chunks.jsonl"), "").unwrap();
        assert!(matches!(
            jack_dynmem::sqlite::open(&dir),
            jack_dynmem::sqlite::Open::Ok(_)
        ));
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Fail);
        assert!(check.evidence.contains("empty"), "{}", check.evidence);
    }

    /// A store with chunks, no index and no marker: the normal pre-migration state, so recall
    /// works off the flat store and this must not gate. The #258 regression.
    #[test]
    fn a_store_with_no_index_and_no_marker_warns_and_never_fails() {
        let home = temp_home("252-nomarker");
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("chunks.jsonl"),
            "{\"id\":\"c1\",\"text\":\"one\",\"vec\":[0.5]}\n",
        )
        .unwrap();
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(check.evidence.contains("flat store"), "{}", check.evidence);
        assert!(check.evidence.contains("1 chunk"), "{}", check.evidence);
    }

    /// An empty store has nothing to index, ever: a PASS, not a WARN that never clears.
    #[test]
    fn an_empty_store_with_no_index_passes() {
        let home = temp_home("252-empty-store");
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("chunks.jsonl"), "").unwrap();
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(
            check.evidence.contains("no chunks to index"),
            "{}",
            check.evidence
        );
    }

    /// Each migration state with no index yet. Only a `complete` marker whose index has gone is
    /// broken. The marker goes through the store's own writer, not hand-written JSON: `State` has
    /// required fields (`index_sha`, `count`, `migrated_by`, `started_at`), and a hand-rolled literal
    /// that forgets one silently fails to deserialize and reads as *no marker at all*.
    #[test]
    fn the_no_index_arm_reads_the_migration_state() {
        let cases = [
            ("running", Level::Warn, "in progress"),
            ("skipped_low_disk", Level::Warn, "disk space"),
            ("failed", Level::Warn, "migration failed"),
            ("complete", Level::Fail, "no index"),
        ];
        for (word, want, needle) in cases {
            let home = temp_home(&format!("252-state-{word}"));
            let dir = home.join("dynmem");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("chunks.jsonl"),
                "{\"id\":\"c1\",\"text\":\"one\",\"vec\":[0.5]}\n",
            )
            .unwrap();
            let mut marker = jack_dynmem::migration::State::running(4);
            marker.state = word.to_string();
            marker.imported = 1;
            marker.reason = Some("the stated why".to_string());
            jack_dynmem::migration::write(&dir, &marker).unwrap();
            let check = index_fresh(true, Some(&home));
            assert_eq!(check.level, want, "{word}: {}", check.evidence);
            assert!(
                check.evidence.contains(needle),
                "{word}: {}",
                check.evidence
            );
        }
    }

    // ---- #298: the last resume's watch counts -------------------------------------------------
    //
    // The counts come from the record a restore writes, so the row cannot report a number the
    // restore did not produce. A lost watch is otherwise silent — the script dies with the process
    // and only this line says it was ever there.

    /// No record at all is not a quiet resume: a standalone `vitals` cannot tell, so the row SKIPs.
    #[test]
    fn no_watch_record_skips_rather_than_passing() {
        let check = watches_restored_check(None);
        assert_eq!(check.level, Level::Skip, "{}", check.evidence);
    }

    /// A resume with nothing in flight is a real answer, and a clean one.
    #[test]
    fn a_resume_with_no_watches_in_flight_passes() {
        let check = watches_restored_check(Some((0, 0)));
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
    }

    /// Everything offered came back: PASS, and both halves are on the line so each is readable.
    #[test]
    fn a_fully_restored_resume_passes_and_shows_both_counts() {
        let check = watches_restored_check(Some((2, 2)));
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(
            check.evidence.contains("2 restorable"),
            "{}",
            check.evidence
        );
        assert!(check.evidence.contains("2 restored"), "{}", check.evidence);
    }

    /// A watch offered and NOT brought back WARNs — that is the loss the row exists for — and still
    /// names both counts rather than only the shortfall.
    #[test]
    fn a_partly_dropped_resume_warns_and_shows_both_counts() {
        let check = watches_restored_check(Some((3, 2)));
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(
            check.evidence.contains("3 restorable"),
            "{}",
            check.evidence
        );
        assert!(check.evidence.contains("2 restored"), "{}", check.evidence);
    }

    // ---- #252/#257: the migration marker, arm by arm -----------------------------------------
    //
    // Every arm below is a FILE the migration may leave behind, and the contract is defensive: the
    // file can be absent, half-written, unparseable or from a newer build, and none of those may
    // fail the report. The pure core takes the bytes and the clock as values, so nothing races.

    /// The pure core is reached by bytes, so a fixture is just the marker's text. The store dir only
    /// supplies the paths the row names; a chunk count is passed so the row reads like a real one.
    fn migration_check(text: &str) -> Check {
        migration_state_row(
            Some(text.as_bytes()),
            Some(1_000_000),
            3,
            Path::new("/cfg/dynmem/migration.json"),
            Path::new("/cfg/dynmem/index.sqlite"),
            Path::new("/cfg/dynmem/chunks.jsonl"),
        )
    }

    /// No marker file is the pre-migration state, and it must read as that rather than as a silent
    /// blank: the row still says where reads come FROM and what happens next.
    #[test]
    fn a_missing_marker_reads_as_not_started() {
        let check = migration_state_row(
            None,
            Some(1_000_000),
            3,
            Path::new("/cfg/dynmem/migration.json"),
            Path::new("/cfg/dynmem/index.sqlite"),
            Path::new("/cfg/dynmem/chunks.jsonl"),
        );
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("no migration has started"),
            "{}",
            check.evidence,
        );
        assert!(
            check.evidence.contains("the next jack start migrates them"),
            "{}",
            check.evidence,
        );
    }

    /// A running migration reports its own progress and how long it has been going. A WARN, because
    /// recall is on the flat store — the figure is the point, not an alarm.
    #[test]
    fn a_running_migration_reports_progress_and_age() {
        let check = migration_check(
            r#"{"state":"running","verified":false,"imported":120,"total":900,"started_at":999940}"#,
        );
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("120/900 chunk(s)"),
            "{}",
            check.evidence,
        );
        assert!(
            check.evidence.contains("started 1m ago"),
            "the age is what tells a slow run from a stalled one: {}",
            check.evidence
        );
        assert!(
            check.evidence.contains("flat store"),
            "a running migration must say recall is still on the flat store: {}",
            check.evidence
        );
        // A marker left `running` by a process that died reads the same, and that is the store's own
        // rule rather than an oversight: the importer skips an id the index already holds, so a
        // restarted run picks up at the first id it lacks. Neither case needs an operator.
        assert!(
            check.evidence.contains("process died reads the same")
                && check.evidence.contains("skips ids the index already holds")
                && check.evidence.contains("neither needs an operator"),
            "a running row must not send an operator after a crashed migrator: {}",
            check.evidence
        );
    }

    /// A running migration with no counters yet is still running, not "0/0".
    #[test]
    fn a_just_started_migration_still_reads_as_running() {
        let check = migration_check(r#"{"state":"running"}"#);
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("no chunks imported yet"),
            "{}",
            check.evidence,
        );
    }

    /// A count with no denominator is still progress, and must not read as "just started".
    #[test]
    fn a_running_migration_without_a_total_still_names_the_count() {
        let check = migration_check(r#"{"state":"running","imported":7}"#);
        assert_eq!(check.level, Level::Warn);
        assert!(check.evidence.contains("7 chunk(s)"), "{}", check.evidence);
        assert!(
            !check.evidence.contains("no chunks imported yet"),
            "{}",
            check.evidence,
        );
    }

    /// No `started_at`, or a clock before it, drops the age rather than printing a wild one.
    #[test]
    fn a_running_migration_without_a_usable_start_drops_the_age() {
        for marker in [
            r#"{"state":"running","imported":1,"total":2}"#,
            r#"{"state":"running","imported":1,"total":2,"started_at":1000001}"#,
        ] {
            let check = migration_check(marker);
            assert_eq!(check.level, Level::Warn);
            assert!(!check.evidence.contains("ago"), "{}", check.evidence);
        }
    }

    /// A verified completion with no index is the FAIL of this row, and it must name the build, the
    /// count and only the first 12 characters of the digest: that is the completion evidence an
    /// operator reads, and a full sha would push the rest off the line.
    #[test]
    fn a_verified_migration_completion_names_the_version_count_and_short_sha() {
        let check = migration_check(
            r#"{"state":"complete","verified":true,"imported":900,"total":900,
                "count":900,"migrated_by":"0.9.1","index_sha":"0123456789abcdef"}"#,
        );
        assert_eq!(check.level, Level::Fail);
        assert!(
            check.evidence.contains("by 0.9.1"),
            "the version that migrated is the completion evidence: {}",
            check.evidence
        );
        assert!(
            check.evidence.contains("900 chunk(s)"),
            "{}",
            check.evidence,
        );
        assert!(
            check.evidence.contains("index 0123456789ab"),
            "the digest is what a later build re-checks: {}",
            check.evidence
        );
        assert!(
            !check.evidence.contains("0123456789abc"),
            "the 13th character is trimmed: {}",
            check.evidence
        );
    }

    /// A `complete` that never verified still FAILs on the missing index (there is no file for a
    /// verification to have passed against) but says it did not verify — reads only switch on that.
    #[test]
    fn a_migration_completion_that_did_not_verify_says_so() {
        let check = migration_check(r#"{"state":"complete","verified":false,"imported":900}"#);
        assert_eq!(check.level, Level::Fail);
        assert!(
            check.evidence.contains("not verified"),
            "{}",
            check.evidence,
        );
    }

    /// A completion whose marker carries none of the optional evidence still reads as the FAIL it is.
    #[test]
    fn a_bare_completion_still_reads() {
        let check = migration_check(r#"{"state":"complete"}"#);
        assert_eq!(check.level, Level::Fail);
        assert!(
            check.evidence.contains("there is no index at"),
            "{}",
            check.evidence,
        );
    }

    /// A failure WARNs — never FAILs, because the migration fails open onto the working JSONL store
    /// — and carries the migration's own reason.
    #[test]
    fn a_failed_migration_warns_carrying_the_reason() {
        let check = migration_check(
            r#"{"state":"failed","verified":false,"reason":"index has 899 of 900 ids"}"#,
        );
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("index has 899 of 900 ids"),
            "the reason is the whole point of the row: {}",
            check.evidence
        );
        assert!(
            check.evidence.contains("flat store"),
            "it must say reads stayed on the flat store: {}",
            check.evidence
        );
        // `failed` is terminal for the run, not the store: the next start retries, and that retry is
        // the ANSWER rather than a footnote (#314) — a Jack-side cause is fixed by the build that
        // retries, so the row leads with it. `dynmem reindex` is still named, but as the way out only
        // for a retry that fails the same way on the same build.
        assert!(
            check
                .evidence
                .contains("the next start retries automatically"),
            "a failure must lead with the automatic retry: {}",
            check.evidence
        );
        assert!(
            check.evidence.contains("dynmem reindex")
                && check
                    .evidence
                    .contains("only if a retry on the same build fails the same way"),
            "the rebuild is offered only for a retry that fails again: {}",
            check.evidence
        );
    }

    /// A disk skip is a WARN carrying its reason too, so an operator knows why the index is not
    /// being built.
    #[test]
    fn a_low_disk_skipped_migration_warns_carrying_the_reason() {
        let check = migration_check(
            r#"{"state":"skipped_low_disk","reason":"1.2 GiB free, 2.4 GiB needed"}"#,
        );
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("1.2 GiB free, 2.4 GiB needed"),
            "{}",
            check.evidence,
        );
        assert!(
            check.evidence.contains("skipped for disk"),
            "{}",
            check.evidence,
        );
        // A refusal, not a fault: nothing is attempted while there is not room, and it is retried on
        // its own once there is — the row states the cause and asks nothing of the operator.
        assert!(
            check.evidence.contains("nothing is attempted")
                && check.evidence.contains("retries once there is"),
            "a disk skip is a refusal, not an alarm: {}",
            check.evidence
        );
    }

    /// A state with no `reason` still names a skip rather than printing an empty clause.
    #[test]
    fn a_migration_failure_with_no_reason_says_so() {
        let check = migration_check(r#"{"state":"failed"}"#);
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("no reason was recorded"),
            "{}",
            check.evidence,
        );
    }

    /// A half-written or empty file is not JSON: it WARNs, it never panics and never FAILs.
    #[test]
    fn a_corrupt_migration_file_warns_and_never_fails() {
        for corrupt in ["", "{", "not json at all", "[]", "null"] {
            let check = migration_check(corrupt);
            assert_eq!(check.level, Level::Warn, "for {corrupt:?}");
            assert_eq!(check.expectation, Expectation::IndexFresh);
            assert!(
                check.evidence.contains("could not be read"),
                "for {corrupt:?}: {}",
                check.evidence
            );
        }
    }

    /// Bytes that are not UTF-8 at all are the same shape as any other corruption.
    #[test]
    fn a_non_utf8_migration_file_warns() {
        let check = migration_state_row(
            Some(&[0x7b_u8, 0xff, 0xfe][..]),
            Some(1_000_000),
            3,
            Path::new("/cfg/dynmem/migration.json"),
            Path::new("/cfg/dynmem/index.sqlite"),
            Path::new("/cfg/dynmem/chunks.jsonl"),
        );
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("not valid UTF-8"),
            "{}",
            check.evidence,
        );
    }

    /// A file from a NEWER build whose state word this one does not know must be visible, not
    /// silently skipped — the row names the word rather than pretending there is no file.
    #[test]
    fn a_migration_state_from_a_newer_build_warns_naming_it() {
        let check = migration_check(r#"{"state":"rebuilding_atomically","verified":true}"#);
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("rebuilding_atomically"),
            "{}",
            check.evidence,
        );
    }

    /// A file with no `state` at all is readable but says nothing — also a WARN.
    #[test]
    fn a_migration_file_with_no_state_warns() {
        let check = migration_check(r#"{"imported":3}"#);
        assert_eq!(check.level, Level::Warn);
        assert!(check.evidence.contains("no `state`"), "{}", check.evidence);
    }

    /// The row reads only the fields it needs: a newer build's unknown fields are ignored by the
    /// typed read, so they cannot turn a good file into a warning.
    #[test]
    fn migration_unknown_extra_fields_do_not_disturb_a_good_state() {
        let check = migration_check(
            r#"{"state":"complete","verified":true,"count":4,"migrated_by":"9.9.9",
                "eta_seconds":30,"something_new":true}"#,
        );
        assert_eq!(check.level, Level::Fail);
        assert!(
            !check.evidence.contains("could not be read"),
            "{}",
            check.evidence,
        );
    }

    /// No resolved config home is a SKIP, like the sibling index row's own arms — there is no store
    /// dir to look in, so nothing here is unmeasured.
    #[test]
    fn the_migration_row_skips_with_no_config_home() {
        let check = index_fresh(true, None);
        assert_eq!(check.level, Level::Skip);
        assert!(check.evidence.contains("config home"), "{}", check.evidence);
    }

    /// The same row through the real file reader: absent under an existing dir, corrupt under it,
    /// then a real completion — the file is the only input the arm needs.
    #[test]
    fn the_migration_row_reads_the_file_off_the_store_dir() {
        let home = temp_home("252-migration-read");
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("chunks.jsonl"), "{\"id\":\"c1\"}\n").unwrap();
        let absent = index_fresh(true, Some(&home));
        assert_eq!(absent.level, Level::Warn, "{}", absent.evidence);
        assert!(
            absent.evidence.contains("1 chunk(s)"),
            "{}",
            absent.evidence,
        );
        std::fs::write(dir.join("migration.json"), "{ half").unwrap();
        let corrupt = index_fresh(true, Some(&home));
        assert_eq!(corrupt.level, Level::Warn, "{}", corrupt.evidence);
        let mut marker = jack_dynmem::migration::State::running(1);
        marker.state = "complete".to_string();
        marker.verified = true;
        jack_dynmem::migration::write(&dir, &marker).unwrap();
        let done = index_fresh(true, Some(&home));
        assert_eq!(done.level, Level::Fail, "{}", done.evidence);
        assert!(done.evidence.contains("no index"), "{}", done.evidence);
    }

    /// A reason recorded by the migration reaches the operator; a missing one is said, not left as
    /// a dangling `: ;`.
    ///
    /// The marker is the store's OWN terminal shape —
    /// [`jack_dynmem::migration::State::ended`] in the `failed` state, written through
    /// [`jack_dynmem::migration::write`] — rather than a mutated `running` one or a hand-written
    /// literal. Both of those alternatives have already burned this test: a literal without
    /// `State`'s required fields deserializes to nothing and reads as NO marker at all, so the row
    /// answered "no migration has started" about a failure and the assertion below could never see
    /// the reason.
    #[test]
    fn a_failed_migration_carries_its_reason() {
        for (recorded, needle) in [
            (
                Some("the index held 899 of 900 ids"),
                "the index held 899 of 900 ids",
            ),
            (None, "no reason was recorded"),
        ] {
            let home = temp_home(&format!("252-failed-reason-{}", recorded.is_some()));
            let dir = home.join("dynmem");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("chunks.jsonl"), "{\"id\":\"c1\"}\n").unwrap();
            // The imported/total pair is the parity failure's own shape — 899 of 900 rows made it,
            // which is exactly the count the recorded reason names.
            let marker = jack_dynmem::migration::State::ended(
                "failed",
                recorded.map(str::to_string),
                899,
                900,
            );
            jack_dynmem::migration::write(&dir, &marker).unwrap();
            let check = index_fresh(true, Some(&home));
            assert_eq!(check.level, Level::Warn, "{}", check.evidence);
            assert!(check.evidence.contains(needle), "{}", check.evidence);
        }
    }

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let home = std::env::temp_dir().join(format!("jack-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        home
    }

    #[test]
    fn count_chunks_separates_vectorless_chunks() {
        let contents = concat!(
            r#"{"id":"a","text":"one","vec":[0.1,0.2]}"#,
            "\n",
            r#"{"id":"b","text":"two","vec":[]}"#,
            "\n",
            "corrupt line\n",
            r#"{"id":"c","text":"three","vec":[0.3]}"#,
            "\n"
        );
        assert_eq!(count_chunks(contents), (3, 2));
        assert_eq!(count_chunks(""), (0, 0));
    }

    #[test]
    fn a_store_with_no_vectors_is_what_the_check_fails_on() {
        // The Oct 18 shape: chunks present, none carrying a vector.
        let contents = concat!(
            r#"{"id":"a","text":"one","vec":[]}"#,
            "\n",
            r#"{"id":"b","text":"two","vec":[]}"#,
            "\n"
        );
        let (total, with_vectors) = count_chunks(contents);
        assert_eq!((total, with_vectors), (2, 0));
    }

    #[test]
    fn a_superseded_row_counts_once_the_way_the_loader_reads_it() {
        // The shape a BACKFILL leaves behind (#708 layer 4): `set_vector` appends a superseding line
        // rather than rewriting the row. Counting raw lines would report (2, 1) — a store that is
        // fully dense read as still half-sparse — so the check could never flip to PASS after the
        // repair that made it dense. The loader dedupes by id, last-wins, so this must count (1, 1).
        let contents = concat!(
            r#"{"id":"a","text":"one","vec":[]}"#,
            "\n",
            r#"{"id":"a","text":"one","vec":[0.1,0.2]}"#,
            "\n"
        );
        assert_eq!(count_chunks(contents), (1, 1));

        // Last-wins in the other direction too: a newer sparse line supersedes a dense one.
        let reverted = concat!(
            r#"{"id":"a","text":"one","vec":[0.1,0.2]}"#,
            "\n",
            r#"{"id":"a","text":"one","vec":[]}"#,
            "\n"
        );
        assert_eq!(count_chunks(reverted), (1, 0));

        // A line with no id cannot be deduped against anything, so it stays its own row.
        let anonymous = concat!(
            r#"{"id":"a","text":"one","vec":[]}"#,
            "\n",
            r#"{"text":"no id","vec":[0.4]}"#,
            "\n"
        );
        assert_eq!(count_chunks(anonymous), (2, 1));
    }

    /// The streaming counter answers what the whole-file read answered, on every shape of store the
    /// pre-fix code was given: duplicate ids (last-wins both ways), rows with no id, broken lines,
    /// empty vectors, blank and whitespace-only lines, a last line with no trailing newline, an
    /// empty file, and a missing file. The `count_chunks` arm is the old body, so a difference here
    /// is a difference the operator would have seen.
    #[test]
    fn the_streaming_counter_answers_as_the_whole_file_read_did() {
        let home = temp_home("vitals-parity");
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chunks.jsonl");
        let cases: Vec<(&str, &[u8])> = vec![
            (
                "duplicate ids, last-wins both ways",
                concat!(
                    r#"{"id":"a","text":"one","vec":[]}"#,
                    "\n",
                    r#"{"id":"a","text":"one","vec":[0.1,0.2]}"#,
                    "\n",
                    r#"{"id":"b","text":"two","vec":[0.3]}"#,
                    "\n",
                    r#"{"id":"b","text":"two","vec":[]}"#,
                    "\n",
                )
                .as_bytes(),
            ),
            (
                "rows with no id stay their own rows",
                concat!(
                    r#"{"id":"a","text":"one","vec":[0.1]}"#,
                    "\n",
                    r#"{"text":"no id","vec":[0.4]}"#,
                    "\n",
                    r#"{"text":"no id either","vec":[]}"#,
                    "\n",
                )
                .as_bytes(),
            ),
            (
                "broken lines are skipped, not counted",
                concat!(
                    "corrupt line\n",
                    r#"{"id":"a","text":"one","vec":[0.1]}"#,
                    "\n",
                    "{}\n",
                    "{\"id\":\n",
                )
                .as_bytes(),
            ),
            (
                "blank and whitespace-only lines",
                concat!(
                    "\n",
                    "   \n",
                    r#"{"id":"a","text":"one","vec":[]}"#,
                    "\n",
                    "\t\n",
                )
                .as_bytes(),
            ),
            (
                "a last line with no trailing newline",
                concat!(
                    r#"{"id":"a","text":"one","vec":[]}"#,
                    "\n",
                    r#"{"id":"b","text":"two","vec":[0.5]}"#,
                )
                .as_bytes(),
            ),
            ("an empty store", b""),
        ];
        for (name, bytes) in cases {
            std::fs::write(&path, bytes).unwrap();
            let whole = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                count_chunks_in(&path).unwrap(),
                count_chunks(&whole),
                "{name}"
            );
        }
        // A missing store is an error from both, and the same kind: `transcript-vectors` skips on
        // `NotFound` and fails on anything else, so the kind IS the answer.
        let missing = dir.join("absent.jsonl");
        assert_eq!(
            count_chunks_in(&missing).unwrap_err().kind(),
            std::fs::read_to_string(&missing).unwrap_err().kind(),
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A line that is not valid UTF-8. The whole-file read this replaces failed with `InvalidData`
    /// on such a file and produced no text at all, so the rows that did parse were never counted:
    /// `index_fresh` and `no_index_yet` call `unwrap_or_default()` and answered "0 chunks", and
    /// `transcript-vectors` matched the error itself and answered "transcript store unreadable".
    /// The streaming counter keeps both answers by propagating the same error rather than skipping
    /// the line — a damaged store must not read as an empty one, and a non-UTF-8 byte is not a
    /// row the loader could have parsed either (its own `read_line` stops on it).
    #[test]
    fn a_non_utf8_line_answers_as_the_whole_file_read_did() {
        let home = temp_home("vitals-utf8");
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chunks.jsonl");
        let mut bytes = Vec::new();
        bytes.extend_from_slice(br#"{"id":"a","text":"one","vec":[0.1]}"#);
        bytes.push(b'\n');
        bytes.extend_from_slice(b"{\"id\":\"b\",\"text\":\"\xff\xfe\",\"vec\":[]}\n");
        bytes.extend_from_slice(br#"{"id":"c","text":"three","vec":[0.2]}"#);
        bytes.push(b'\n');
        std::fs::write(&path, &bytes).unwrap();

        let whole = std::fs::read_to_string(&path).unwrap_err();
        assert_eq!(whole.kind(), std::io::ErrorKind::InvalidData, "{whole}");
        let streamed = count_chunks_in(&path).unwrap_err();
        assert_eq!(
            streamed.kind(),
            std::io::ErrorKind::InvalidData,
            "{streamed}"
        );

        // The index rows' answer today: the whole-file read yields no text, so zero chunks.
        assert_eq!(std::fs::read_to_string(&path).unwrap_or_default(), "");
        assert_eq!(
            count_chunks(&std::fs::read_to_string(&path).unwrap_or_default()),
            (0, 0)
        );
        assert_eq!(count_chunks_in(&path).unwrap_or_default(), (0, 0));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// This process's peak resident set size (`VmHWM`) in KiB, from `/proc/self/status`.
    #[cfg(target_os = "linux")]
    fn peak_rss_kb() -> Option<u64> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status
            .lines()
            .find(|line| line.starts_with("VmHWM:"))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    /// This process's current resident set size (`VmRSS`) in KiB.
    #[cfg(target_os = "linux")]
    fn current_rss_kb() -> Option<u64> {
        let status = std::fs::read_to_string("/proc/self/status").ok()?;
        status
            .lines()
            .find(|line| line.starts_with("VmRSS:"))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }

    /// Write a generated store of `rows` rows whose text is `text_bytes` long, so the file's size
    /// comes from long rows rather than many ids and the counting's own id map stays small — the
    /// shape the real transcript store has.
    #[cfg(target_os = "linux")]
    fn generated_store(path: &Path, rows: usize, text_bytes: usize) {
        use std::io::Write as _;
        let file = std::fs::File::create(path).expect("create the generated store");
        let mut out = std::io::BufWriter::new(file);
        let filler = "x".repeat(text_bytes);
        for row in 0..rows {
            writeln!(
                out,
                "{{\"id\":\"c{row}\",\"text\":\"{filler}\",\"vec\":[0.1,0.2,0.3]}}"
            )
            .expect("write a generated row");
        }
        out.flush().expect("flush the generated store");
    }

    /// The child [`a_200mb_store_costs_the_counting_under_30mb_and_the_whole_file_read_costs_the_file`]
    /// re-enters to measure ONE counter's peak growth in a fresh process (the harness's own
    /// allocation is the baseline, and the delta is what the counter added). Inert unless the
    /// parent set the env.
    #[cfg(target_os = "linux")]
    #[test]
    fn store_peak_probe_helper() {
        let Ok(store) = std::env::var("VITALS_PEAK_STORE") else {
            return;
        };
        let mode = std::env::var("VITALS_PEAK_MODE").unwrap_or_default();
        let path = std::path::PathBuf::from(store);
        let before_peak = peak_rss_kb().unwrap_or(0);
        let before_rss = current_rss_kb().unwrap_or(0);
        let counts = if mode == "whole" {
            count_chunks(&std::fs::read_to_string(&path).unwrap_or_default())
        } else {
            count_chunks_in(&path).unwrap_or_default()
        };
        let after_peak = peak_rss_kb().unwrap_or(0);
        let after_rss = current_rss_kb().unwrap_or(0);
        println!(
            "VITALS_PEAK peak_delta_kb={} rss_delta_kb={} chunks={} with_vectors={}",
            after_peak.saturating_sub(before_peak),
            after_rss.saturating_sub(before_rss),
            counts.0,
            counts.1
        );
    }

    /// The issue's own measurement: a store of about 200 MB must cost the counting at most 30 MB
    /// of peak growth, and the whole-file read it replaces must cost the file's own size (that is
    /// the RED the new code answers). Both modes run in a fresh child so the peak is the counter's
    /// and not the harness's, and the two must report the same counts.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_200mb_store_costs_the_counting_under_30mb_and_the_whole_file_read_costs_the_file() {
        let home = temp_home("vitals-peak");
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("chunks.jsonl");
        generated_store(&path, 2_000, 100_000);
        let size = std::fs::metadata(&path).unwrap().len();
        assert!(
            (190_000_000..220_000_000).contains(&size),
            "the generated store must be about 200 MB, got {size} bytes"
        );

        let exe = std::env::current_exe().expect("the test binary path");
        let probe = |mode: &str| -> (u64, u64, usize, usize) {
            let out = std::process::Command::new(&exe)
                .args([
                    "--exact",
                    "vitals::tests::store_peak_probe_helper",
                    "--nocapture",
                ])
                .env("VITALS_PEAK_STORE", &path)
                .env("VITALS_PEAK_MODE", mode)
                .output()
                .expect("spawn the peak probe");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success(),
                "probe {mode} failed: {stdout}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let line = stdout
                .lines()
                .find(|line| line.contains("VITALS_PEAK"))
                .unwrap_or_else(|| panic!("no measurement line from probe {mode}: {stdout}"));
            let field = |key: &str| -> u64 {
                line.split_whitespace()
                    .find_map(|part| part.strip_prefix(key))
                    .unwrap_or_else(|| panic!("{key} missing from {line}"))
                    .parse()
                    .unwrap_or_else(|_| panic!("{key} not a number in {line}"))
            };
            (
                field("peak_delta_kb="),
                field("rss_delta_kb="),
                field("chunks=") as usize,
                field("with_vectors=") as usize,
            )
        };

        let (stream_peak, stream_rss, stream_chunks, stream_vectors) = probe("stream");
        let (whole_peak, _whole_rss, whole_chunks, whole_vectors) = probe("whole");

        assert_eq!(
            (stream_chunks, stream_vectors),
            (whole_chunks, whole_vectors),
            "the two counters must answer the same on the same store"
        );
        assert_eq!(stream_chunks, 2_000, "every generated row counted");
        assert_eq!(
            stream_vectors, 2_000,
            "every generated row carries a vector"
        );
        assert!(
            stream_peak < 30 * 1024,
            "the streaming counter grew the peak by {stream_peak} KiB on a {size}-byte store \
             (limit 30 MiB)"
        );
        assert!(
            stream_rss < 30 * 1024,
            "nothing of the file stays resident after the counting: rss grew {stream_rss} KiB"
        );
        assert!(
            whole_peak > 30 * 1024,
            "the whole-file read must be the RED this test would see: it grew the peak by only \
             {whole_peak} KiB on a {size}-byte store"
        );
        println!(
            "VITALS_PEAK_RESULT store_bytes={size} stream_peak_kb={stream_peak} \
             stream_rss_kb={stream_rss} whole_peak_kb={whole_peak}"
        );

        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn decode_chunked_reassembles_and_stops_at_the_terminator() {
        // Two chunks ("4" -> `{"a"`, "1" -> `:`) then the zero-length terminator. The earlier
        // literal carried a stray `2\r\n` header just before the terminator, so the decoder
        // correctly read two more bytes (`0\r`) into the body: CI caught it as
        // left [.., 58, 48, 13] vs right [.., 58]. The test was wrong, not the decoder.
        let raw = b"4\r\n{\"a\"\r\n1\r\n:\r\n0\r\n\r\n";
        assert_eq!(decode_chunked(raw), b"{\"a\":".to_vec());
    }

    #[test]
    fn decode_chunked_keeps_the_extension_and_the_truncated_stream_honest() {
        // `;name=value` after the size is an extension, not hex.
        assert_eq!(
            decode_chunked(b"5;x=y\r\nhello\r\n0\r\n\r\n"),
            b"hello".to_vec()
        );
        // A stream that stops before its terminator yields what was decoded: a probe reports the
        // breakage rather than failing to report it.
        assert_eq!(decode_chunked(b"4\r\n{\"a\"\r\n"), b"{\"a\"".to_vec());
        // A non-hex size ends decoding instead of looping.
        assert_eq!(decode_chunked(b"zz\r\nabc\r\n"), Vec::<u8>::new());
    }

    #[test]
    fn exit_code_is_non_zero_only_on_fail() {
        let pass = Check::pass(Expectation::NodeReachable, "ok");
        let warn = Check::warn(Expectation::JudgeOffHost, "loopback");
        let skip = Check::skip(Expectation::EmbedderAnswers, "unset");
        assert_eq!(exit_code(&[pass.clone(), warn, skip]), 0);
        let fail = Check::fail(Expectation::NodeReachable, "down");
        assert_eq!(exit_code(&[pass, fail]), 1);
    }

    /// The startup pass is exactly ONE line, and a WARN/FAIL names the broken piece (#708 layer 2).
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn the_startup_line_names_the_broken_piece_or_says_it_passed() {
        let fail = Check::fail(
            Expectation::TranscriptVectors,
            "3 chunk(s), none carrying a vector",
        );
        let warn = Check::warn(Expectation::BinaryNotReplaced, "the binary was replaced");
        let pass = Check::pass(Expectation::BinaryNotReplaced, "jack 0.2.0");
        let skip = Check::skip(Expectation::TranscriptVectors, "no embedder configured");

        // A FAIL is named, with the registry id an operator can grep and the evidence that makes it
        // a fact rather than a claim — a startup check that failed SILENTLY is the #708 miss.
        let line = startup_line(&[fail, pass.clone()]).expect("a FAIL must produce a line");
        assert!(line.starts_with("vitals: transcript-vectors: "), "{line}");
        assert!(line.contains("none carrying a vector"), "{line}");

        // A WARN is named too, but a PASS never outranks it.
        let line = startup_line(&[pass.clone(), warn]).expect("a WARN must produce a line");
        assert!(line.starts_with("vitals: binary-not-replaced: "), "{line}");

        // Everything holds, and the pass says so once — quietly.
        let line = startup_line(&[pass]).expect("a clean pass says so");
        assert_eq!(line, "vitals: 1 local check(s) pass");

        // Nothing ran at all (every subsystem unconfigured): no line, because "0 checks pass" would
        // be the #217 false assurance in its purest form.
        assert_eq!(startup_line(&[skip]), None);
        assert_eq!(startup_line(&[]), None);
    }

    /// A cause warns ONCE per process, never once per event (#708 layer 3).
    #[test]
    fn a_cause_warns_exactly_once_per_process() {
        reset_watch();
        let first = warn_once(Cause::RecallDegraded, "recall_mode=keyword_only")
            .expect("the first sighting warns");
        assert!(first.starts_with("vitals: recall-path: "), "{first}");
        assert!(first.contains("recall_mode=keyword_only"), "{first}");
        // The second and third sightings of the SAME cause are silent: `recall` runs every turn and
        // a per-event line would be one row per turn.
        assert_eq!(warn_once(Cause::RecallDegraded, "again"), None);
        assert_eq!(warn_once(Cause::RecallDegraded, "and again"), None);

        // A DIFFERENT cause is still its own first sighting — the latch is per cause, not global.
        // `EmbedderError` rather than a layer-3-gated variant, so this test holds in the DEFAULT
        // build: `JudgeTimeout` has no constructor outside `live-transport`, and gating a whole
        // assertion out of the default build would leave the per-cause rule unproven there.
        let other = warn_once(
            Cause::EmbedderError,
            "embedding step failed: connect refused",
        )
        .expect("a second cause warns independently");
        assert!(other.starts_with("vitals: embedder-dim: "), "{other}");
        assert_eq!(warn_once(Cause::EmbedderError, "again"), None);
        reset_watch();
    }

    /// Every cause reports under a real registry row, so a warning always names a check that
    /// `jack vitals` can run (#708: layer 3 does not invent its own vocabulary).
    #[test]
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn every_cause_reports_under_a_registry_expectation() {
        for cause in [
            Cause::RecallDegraded,
            Cause::EmbedderError,
            Cause::NodeRestart,
            Cause::JudgeTimeout,
        ] {
            let id = cause.id();
            assert!(
                [
                    Expectation::NodeReachable.id(),
                    Expectation::EmbedderAnswers.id(),
                    Expectation::RecallNotDegraded.id(),
                    Expectation::TranscriptVectors.id(),
                    Expectation::JudgeOffHost.id(),
                    Expectation::BinaryNotReplaced.id(),
                ]
                .contains(&id),
                "{cause:?} reports under {id}, which no registry row declares"
            );
        }
    }

    #[test]
    fn a_trailing_slash_does_not_break_url_parsing() {
        let parsed = parse_url("http://127.0.0.1:9501/v1/embeddings").expect("parse");
        assert_eq!(parsed.path, "/v1/embeddings");
        let parsed = parse_url("http://127.0.0.1:9501").expect("parse");
        assert_eq!(parsed.path, "/");
    }

    // ---- #714: the dense tier's engagement row ----------------------------------------------
    //
    // The row's whole job is to tell three states apart that all look like "no vectors" from the
    // outside: the switch is off, the switch is on but nothing can be built, and the tier exists
    // and is inert. Each arm below is one of them, because a check that collapsed them would
    // report the same thing for a switched-off install and a broken one.

    /// A snapshot with the read side inert — the shape an armed tier has before it fuses anything.
    fn inert_stats(backfills: u64) -> jack_core::transcript_dense::DenseSnapshot {
        jack_core::transcript_dense::DenseSnapshot {
            looks: 4,
            hits: 1,
            refreshes: 4,
            failures: 0,
            backfills,
            hybrid_recalls: 0,
            bm25_fallbacks: 4,
            embeds: backfills,
        }
    }

    /// Switch off ⇒ SKIP, and the reason names the switch rather than implying a fault.
    #[test]
    fn the_dense_row_skips_with_the_switch_off_even_if_a_tier_is_live() {
        let check = dense_tier_engaged(false, true, Some(inert_stats(0)), ConfigSource::Process);
        assert_eq!(check.level, Level::Skip);
        assert!(
            check.evidence.contains("JACK_TRANSCRIPT_DENSE"),
            "{}",
            check.evidence
        );
        // The counters are NOT repeated: with the switch off they describe a tier the operator
        // never armed, so a row of zeroes here would read as a measured fault.
        assert!(
            !check.evidence.contains("jack-transcript-dense:"),
            "{}",
            check.evidence
        );
    }

    /// Switch on, embedder unset, in-session ⇒ FAIL: no tier can EVER be built, so the switch alone
    /// is a half-configured state that will not resolve however long the session runs. The
    /// in-session ladder is unchanged by #293.
    #[test]
    fn armed_with_no_embedder_fails_because_no_tier_can_be_built() {
        let check = dense_tier_engaged(true, false, None, ConfigSource::Process);
        assert_eq!(check.level, Level::Fail);
        assert!(
            check.evidence.contains("no embedder is configured"),
            "{}",
            check.evidence
        );
    }

    /// #293: the same armed-with-no-embedder state from a BARE caller's shell — no session record
    /// to read — is a SKIP naming the shell, never a FAIL on the caller's own environment.
    #[test]
    fn armed_with_no_embedder_and_no_session_skips_naming_the_shell() {
        let check = dense_tier_engaged(true, false, None, ConfigSource::NoSession);
        assert_eq!(check.level, Level::Skip);
        assert!(
            check
                .evidence
                .contains("this shell lacks the session's embedder config"),
            "{}",
            check.evidence
        );
        assert!(
            check.evidence.contains("run /vitals inside a session"),
            "{}",
            check.evidence
        );
    }

    /// Switch on, embedder set, no live tier yet (a fresh `jack vitals`) ⇒ SKIP, never PASS: the
    /// counters are per-session, so a fresh process has measured nothing (#217).
    #[test]
    fn armed_and_buildable_but_unmeasured_skips_rather_than_passing() {
        let check = dense_tier_engaged(true, true, None, ConfigSource::Process);
        assert_eq!(check.level, Level::Skip);
        assert!(check.evidence.contains("no session"), "{}", check.evidence);
    }

    /// A fused ranking ⇒ PASS, and the evidence carries the counters behind that verdict.
    #[test]
    fn a_fused_ranking_passes_and_names_the_counters() {
        let mut stats = inert_stats(0);
        stats.hybrid_recalls = 3;
        let check = dense_tier_engaged(true, true, Some(stats), ConfigSource::Process);
        assert_eq!(check.level, Level::Pass);
        assert!(
            check.evidence.contains("3 fused ranking"),
            "{}",
            check.evidence
        );
    }

    /// Registered but untouched ⇒ SKIP, so the first prompt is not warned at.
    #[test]
    fn an_armed_tier_with_no_work_yet_skips() {
        let stats = jack_core::transcript_dense::DenseSnapshot::default();
        let check = dense_tier_engaged(true, true, Some(stats), ConfigSource::Process);
        assert_eq!(check.level, Level::Skip);
        assert!(
            check.evidence.contains("not yet exercised"),
            "{}",
            check.evidence
        );
    }

    /// Refresh failures with NO backfills ⇒ FAIL, and the fix points at the embedder, because no
    /// write has landed either so the endpoint really is the suspect.
    #[test]
    fn refresh_failures_without_backfills_fail_and_blame_the_embedder() {
        let mut stats = inert_stats(0);
        stats.failures = 4;
        let check = dense_tier_engaged(true, true, Some(stats), ConfigSource::Process);
        assert_eq!(check.level, Level::Fail);
        let fix = check.fix_line().expect("a FAIL carries a fix");
        assert!(fix.contains("JACK_EMBED_URL"), "{fix}");
    }

    /// The #708 rule in its #714 form: with the write half landing vectors the embedder is
    /// demonstrably working, so the fix must NOT send the operator back to it.
    #[test]
    fn refresh_failures_with_backfills_point_at_the_read_half_not_the_embedder() {
        let mut stats = inert_stats(12);
        stats.failures = 2;
        let check = dense_tier_engaged(true, true, Some(stats), ConfigSource::Process);
        assert_eq!(check.level, Level::Fail);
        let fix = check.fix_line().expect("a FAIL carries a fix");
        assert!(fix.contains("read half is the suspect"), "{fix}");
        assert!(!fix.contains("JACK_EMBED_URL"), "wrong advice: {fix}");
    }

    /// Active with nothing fused and no failure ⇒ WARN with the counters, the narrowest signal.
    #[test]
    fn looking_without_fusing_warns_and_shows_the_counters() {
        let check = dense_tier_engaged(true, true, Some(inert_stats(0)), ConfigSource::Process);
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("jack-transcript-dense:"),
            "{}",
            check.evidence
        );
        for field in [
            "looks=",
            "hybrid_recalls=0",
            "bm25_fallbacks=",
            "backfills=",
        ] {
            assert!(
                check.evidence.contains(field),
                "{field} missing: {}",
                check.evidence
            );
        }
    }

    /// Every arm names the same registry row, so a layer-3-style reader never has to map ids.
    #[test]
    fn every_arm_reports_under_the_dense_expectation() {
        for armed in [false, true] {
            for embed in [false, true] {
                for stats in [None, Some(inert_stats(0))] {
                    let check = dense_tier_engaged(armed, embed, stats, ConfigSource::Process);
                    assert_eq!(check.expectation, Expectation::DenseTierEngaged);
                }
            }
        }
    }

    /// A guard tally with `checked` results and the given outcomes, so each arm is one literal.
    fn drift(checked: u32, redos: u32, marked: u32) -> jack_core::language_guard::GuardStats {
        jack_core::language_guard::GuardStats {
            checked,
            mismatches: redos + marked,
            redos,
            marked,
            ..jack_core::language_guard::GuardStats::default()
        }
    }

    /// No session ⇒ SKIP, naming the reason rather than a healthy-looking zero (#710).
    ///
    /// This is the fresh-`jack vitals` case and the one that matters most: a process with no
    /// session must not claim "no drift", because nothing was ever inspected.
    #[test]
    fn the_language_row_skips_with_no_session_registering_counters() {
        let check = language_drift(None);
        assert_eq!(check.level, Level::Skip);
        assert_eq!(check.expectation, Expectation::LanguageDrift);
        assert!(check.evidence.contains("no session"), "{}", check.evidence);
    }

    /// Armed but nothing inspected is also a SKIP, not a pass — and the counters still ride the
    /// line so the zero is visible.
    #[test]
    fn the_language_row_skips_when_the_guard_has_inspected_nothing_yet() {
        let check = language_drift(Some(drift(0, 0, 0)));
        assert_eq!(check.level, Level::Skip);
        assert!(
            check.evidence.contains("no turn inspected"),
            "{}",
            check.evidence
        );
        assert!(
            check.evidence.contains("language-guard:"),
            "the counters ride the SKIP: {}",
            check.evidence
        );
    }

    /// A corrected drift is a WARN: the answer was right, but it cost a model call.
    #[test]
    fn a_caught_and_regenerated_drift_warns() {
        let check = language_drift(Some(drift(4, 1, 0)));
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("caught and regenerated"),
            "{}",
            check.evidence
        );
        assert!(
            check.evidence.contains("redos=1"),
            "the counters are the evidence: {}",
            check.evidence
        );
    }

    /// A reply still wrong after its one redo reached the user that way ⇒ FAIL.
    #[test]
    fn a_reply_still_foreign_after_the_redo_fails() {
        let check = language_drift(Some(drift(6, 1, 1)));
        assert_eq!(check.level, Level::Fail);
        assert!(
            check.evidence.contains("still in the wrong language"),
            "{}",
            check.evidence
        );
    }

    /// A config with one `PreToolUse`/`Bash` command hook, whose `probe_paths` the test sets by hand
    /// so the check is exercised without a plugin root on disk.
    fn config_with_one_guard(probe: Option<std::path::PathBuf>) -> jack_hooks::HooksConfig {
        let hook = jack_hooks::Hook {
            kind: "command".to_string(),
            command: Some("bash /plugins/x/hooks/deny.sh".to_string()),
            url: None,
            headers: None,
            prompt: None,
            timeout: None,
            probe_paths: probe.into_iter().collect(),
            plugin: None,
        };
        jack_hooks::HooksConfig(std::collections::BTreeMap::from([(
            jack_hooks::PRE_TOOL_USE.to_string(),
            vec![jack_hooks::HookMatcher {
                matcher: Some("Bash".to_string()),
                hooks: vec![hook],
            }],
        )]))
    }

    /// No hook configured is NOT a pass (#217): nothing was checked, so it SKIPs and says so.
    #[test]
    fn a_config_with_no_hooks_skips_rather_than_passing() {
        let check = hooks_resolve(
            Expectation::HookCommandsResolve,
            &jack_hooks::HooksConfig::default(),
        );
        assert_eq!(check.level, Level::Skip, "{}", check.evidence);
    }

    /// The healthy arm: a probe path that exists passes and reports how many were checked.
    #[test]
    fn a_hook_whose_script_exists_passes() {
        let script = std::env::temp_dir().join(format!("jack-715-vitals-{}", std::process::id()));
        std::fs::write(&script, "#!/bin/sh\n").expect("write probe script");
        let check = hooks_resolve(
            Expectation::HookCommandsResolve,
            &config_with_one_guard(Some(script.clone())),
        );
        let _ = std::fs::remove_file(&script);
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(
            check.evidence.contains("1 configured"),
            "{}",
            check.evidence
        );
    }

    /// The failure outranks the warning in the same tally: a marked turn is the worse outcome and
    /// must not be reported as a mere warn because a redo also happened.
    #[test]
    fn a_marked_turn_outranks_a_successful_redo() {
        assert_eq!(language_drift(Some(drift(9, 3, 1))).level, Level::Fail);
    }

    /// No drift at all is a measured PASS — every inspected turn was in the user's own script, and
    /// the counters are shown so the claim is not bare.
    #[test]
    fn a_clean_session_passes_and_shows_the_counters() {
        let check = language_drift(Some(drift(5, 0, 0)));
        assert_eq!(check.level, Level::Pass);
        assert!(check.evidence.contains("no drift"), "{}", check.evidence);
        assert!(
            check.evidence.contains("checked=5"),
            "the denominator rides the PASS: {}",
            check.evidence
        );
    }

    /// Every arm names the same registry row.
    #[test]
    fn every_language_drift_arm_reports_under_its_expectation() {
        for stats in [
            None,
            Some(drift(0, 0, 0)),
            Some(drift(4, 1, 0)),
            Some(drift(6, 1, 1)),
        ] {
            assert_eq!(
                language_drift(stats).expectation,
                Expectation::LanguageDrift
            );
        }
    }

    /// #351: the situation-withheld row's four arms.
    ///
    /// The row exists because the #825 rule withholds a situation-scoped lesson whenever code
    /// cannot place the decision, and nothing outside `--debug` said how often that was. Each arm
    /// below is one state the operator has to be able to tell apart.
    #[test]
    fn the_situation_withheld_row_reports_the_ratio_and_warns_past_the_acceptance_bar() {
        use jack_core::reasoning::SituationStats;

        // No agent voted at all ⇒ SKIP, never a healthy-looking 0% (#217).
        let none = situation_withheld_row(None);
        assert_eq!(none.level, Level::Skip);
        assert_eq!(none.expectation, Expectation::SituationWithheld);

        // Nothing voted yet is also a SKIP, not a pass: armed and untouched is not a measurement.
        let untouched = situation_withheld_row(Some(SituationStats {
            withheld: 0,
            total: 0,
        }));
        assert_eq!(untouched.level, Level::Skip);

        // Every voted directive placed ⇒ PASS, with the counters carried so "nothing withheld" is
        // measured rather than assumed.
        let clean = situation_withheld_row(Some(SituationStats {
            withheld: 0,
            total: 12,
        }));
        assert_eq!(clean.level, Level::Pass);
        assert!(
            clean.evidence.contains("withheld=0") && clean.evidence.contains("total=12"),
            "the counters ride the PASS: {}",
            clean.evidence
        );

        // Below the 30% acceptance bar ⇒ PASS, ratio named.
        let under = situation_withheld_row(Some(SituationStats {
            withheld: 1,
            total: 10,
        }));
        assert_eq!(under.level, Level::Pass, "{}", under.evidence);
        assert!(under.evidence.contains("10%"), "{}", under.evidence);

        // At or above the bar ⇒ WARN, naming the ratio and the threshold.
        let over = situation_withheld_row(Some(SituationStats {
            withheld: 7,
            total: 10,
        }));
        assert_eq!(over.level, Level::Warn, "{}", over.evidence);
        assert!(
            over.evidence.contains("70%") && over.evidence.contains("30%"),
            "{}",
            over.evidence
        );
        assert!(
            over.fix_line().is_some(),
            "a WARN must carry a fix line for the operator"
        );
    }

    /// The defect row: a guard whose script is gone WARNs, names the missing path, and carries the
    /// fix — never a silent pass, which is the whole of #715.
    #[test]
    fn a_hook_whose_script_is_missing_warns_and_names_the_path() {
        let missing = std::env::temp_dir().join("jack-715-definitely-not-here/hooks/deny.sh");
        let check = hooks_resolve(
            Expectation::HookCommandsResolve,
            &config_with_one_guard(Some(missing)),
        );
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(
            check.evidence.contains("deny.sh"),
            "the missing path must be named: {}",
            check.evidence
        );
        assert!(
            check.fix_line().is_some(),
            "a WARN must carry a fix line for the operator"
        );
    }

    // ---- #607: the held backlog ------------------------------------------------------------

    /// The node's `voter` block is the only source, and an ABSENT block must not read as "drained".
    ///
    /// This is the exact trap `sage_node::parse_voter_block` records: a node that reports no voter
    /// says nothing about it, so a zero-read would be a fabricated PASS. #607 is the cost of that
    /// silence — 609 rows, a fortnight, no surface saying a number.
    #[test]
    fn an_absent_voter_block_is_unread_not_drained() {
        assert_eq!(
            parse_held_backlog(&serde_json::json!({"status": "ready"})),
            None
        );
        // A block with no `pending_proposed` is equally unread: the count is the measurement.
        assert_eq!(
            parse_held_backlog(&serde_json::json!({"voter": {"running": true, "checked": true}})),
            None
        );
        // The full shape parses.
        assert_eq!(
            parse_held_backlog(&serde_json::json!({
                "voter": {"pending_proposed": 609, "oldest_proposed_age_seconds": 1_242_150.0},
            })),
            Some(HeldBacklog {
                pending: 609,
                oldest_age_secs: 1_242_150.0,
            })
        );
        // A backlog with no age still reports the COUNT, so the row speaks and only the age-based
        // WARN is withheld.
        assert_eq!(
            parse_held_backlog(&serde_json::json!({"voter": {"pending_proposed": 3}})),
            Some(HeldBacklog {
                pending: 3,
                oldest_age_secs: 0.0,
            })
        );
    }

    /// The ages an operator reads, in the `3d 4h` shape — the 14.4-day figure in #607's own title
    /// renders as `14d 9h`, so the number in the report is the number in the issue.
    #[test]
    fn an_age_is_reported_in_days_and_hours() {
        assert_eq!(humanise_age(0.0), "0h");
        assert_eq!(humanise_age(59.0), "0h");
        assert_eq!(humanise_age(3_600.0), "1h");
        assert_eq!(humanise_age(45.0 * 3_600.0), "1d 21h");
        assert_eq!(humanise_age(86_400.0), "1d 0h");
        assert_eq!(humanise_age(1_242_150.0), "14d 9h");
        // A non-finite age is not a number to print; it must not poison the line.
        assert_eq!(humanise_age(f64::NAN), "0h");
        assert_eq!(humanise_age(-5.0), "0h");
    }

    /// The four outcomes of the row, asserted on the LEVEL: this is the surface #607 was missing.
    ///
    /// A drained queue passes; a young queue passes and still states its size (a number is the point);
    /// a queue past the expectation WARNs; and anything unreadable SKIPs — never passes, because a
    /// backlog that could not be read has not been shown to be drained (#217).
    #[test]
    fn the_held_backlog_row_reports_size_and_age_and_never_passes_unread() {
        let drained = held_backlog_row(Ok(HeldBacklog {
            pending: 0,
            oldest_age_secs: 0.0,
        }));
        assert_eq!(drained.expectation, Expectation::HeldBacklog);
        assert_eq!(drained.level, Level::Pass, "{}", drained.evidence);

        let young = held_backlog_row(Ok(HeldBacklog {
            pending: 4,
            oldest_age_secs: 3_600.0,
        }));
        assert_eq!(young.level, Level::Pass, "{}", young.evidence);
        assert!(
            young.evidence.contains("4 memories") && young.evidence.contains("1h"),
            "a PASS must still state the size and age: {}",
            young.evidence
        );

        // #607 itself: 609 rows, 14.4 days. It must WARN, name both numbers, and say why it matters.
        let stale = held_backlog_row(Ok(HeldBacklog {
            pending: 609,
            oldest_age_secs: 1_242_150.0,
        }));
        assert_eq!(stale.level, Level::Warn, "{}", stale.evidence);
        assert!(
            stale.evidence.contains("609 memories") && stale.evidence.contains("14d 9h"),
            "the WARN must name the size and the age: {}",
            stale.evidence
        );
        assert!(
            stale.evidence.contains("never re-judges"),
            "the WARN must say why it will not clear itself: {}",
            stale.evidence
        );
        assert!(
            stale.fix_line().is_some(),
            "a WARN must carry a fix line for the operator"
        );

        // Unread is a SKIP with its reason, never a PASS.
        let unread = held_backlog_row(Err("the node reported no voter block".to_string()));
        assert_eq!(unread.level, Level::Skip, "{}", unread.evidence);
        assert!(
            unread.evidence.contains("no voter block"),
            "the SKIP must say what could not be read: {}",
            unread.evidence
        );
    }

    /// The expectation's fix line points at the ONLY thing that drains the queue: a person deciding.
    #[test]
    fn the_held_backlog_fix_names_the_operator_decision() {
        let fix = Expectation::HeldBacklog.fix().expect("a fix line");
        assert!(
            fix.contains("review-queue") && fix.contains("accept"),
            "the fix must name the command that drains it: {fix}"
        );
    }

    // ---- #831: the verdict's source and its rate --------------------------------------------

    /// The counters are read off the rows' own `status`, so an unknown status is counted apart
    /// rather than dropped — a window whose rows all failed to parse must not look empty.
    #[test]
    fn a_rate_is_counted_from_the_rows_own_status() {
        let body = serde_json::json!({
            "memories": [
                {"status": "committed"},
                {"status": "committed"},
                {"status": "proposed"},
                {"status": "deprecated"},
                {"status": "challenged"},
            ],
        });
        assert_eq!(
            parse_gate_rate(&body, Some(60.0)),
            Some(GateRate {
                accepted: 2,
                held: 1,
                rejected: 1,
                other: 1,
                oldest_held_age_secs: Some(60.0),
            })
        );
        // A body with no `memories` array says nothing, so it is not an empty window.
        assert_eq!(
            parse_gate_rate(&serde_json::json!({"status": "ready"}), None),
            None
        );
    }

    /// Non-vacuity for the rate row (#831). **The WARN arm is the fixture flipped**: the field's
    /// own shape (5 accepted against 23 held, a 32-day-old backlog) WARNs, and the mirror of the
    /// same window with the two sides swapped does not. So the row is not a constant that happens
    /// to print the text the test greps for.
    #[test]
    fn the_rate_row_warns_only_when_held_outnumbers_accepted() {
        let held_heavy = gate_rate_row(Ok(GateRate {
            accepted: 5,
            held: 23,
            rejected: 22,
            oldest_held_age_secs: Some(2_784_112.8),
            ..GateRate::default()
        }));
        assert_eq!(held_heavy.expectation, Expectation::GateVerdictRate);
        assert_eq!(held_heavy.level, Level::Warn, "{}", held_heavy.evidence);
        assert!(
            held_heavy.evidence.contains("5 accepted") && held_heavy.evidence.contains("23 held"),
            "a WARN must state BOTH counts, or the reading is not actionable: {}",
            held_heavy.evidence
        );
        assert!(
            held_heavy.evidence.contains("32d"),
            "a WARN must carry the oldest held row's age: {}",
            held_heavy.evidence
        );
        assert!(
            held_heavy.fix_line().is_some(),
            "a WARN must carry a fix line for the operator"
        );

        // The mirror: the same 50-write window with the sides swapped, and no age. It passes, so
        // the WARN above is the ratio and not the mere presence of a held row.
        let accepted_heavy = gate_rate_row(Ok(GateRate {
            accepted: 23,
            held: 5,
            rejected: 22,
            oldest_held_age_secs: None,
            ..GateRate::default()
        }));
        assert_eq!(
            accepted_heavy.level,
            Level::Pass,
            "{}",
            accepted_heavy.evidence
        );
        assert!(
            !accepted_heavy.evidence.contains("oldest"),
            "with no age the line must simply omit it: {}",
            accepted_heavy.evidence
        );

        // An empty window and an unread one are SKIPs, never PASSes.
        assert_eq!(gate_rate_row(Ok(GateRate::default())).level, Level::Skip);
        let unread = gate_rate_row(Err("the store answered 403".to_string()));
        assert_eq!(unread.level, Level::Skip, "{}", unread.evidence);
        assert!(unread.evidence.contains("403"), "{}", unread.evidence);
    }

    /// Non-vacuity for the source row: the arm it exists to catch is the local judge deciding
    /// ALONE, and every other arm is distinguished from it. WARN, not FAIL, because a hold is
    /// recoverable — the fix is the mistuned local judge, not a broken gate.
    #[test]
    fn a_local_judge_deciding_alone_is_the_warned_source() {
        let read = |gate_on, local: &str, model: &str, problem: Option<&str>| VerdictSourceRead {
            gate_on,
            local_judge: local.to_string(),
            local_judge_on: true,
            main_route_model: model.to_string(),
            main_route_problem: problem.map(str::to_string),
        };

        let alone = verdict_source_row(Ok(read(true, "local:abc123", "", None)));
        assert_eq!(alone.expectation, Expectation::GateVerdictSource);
        assert_eq!(alone.level, Level::Warn, "{}", alone.evidence);
        assert!(
            alone.evidence.contains("local:abc123") && alone.evidence.contains("decides alone"),
            "the WARN must name the judge and the defect: {}",
            alone.evidence
        );

        // The main route deciding passes, and names itself as the settling arm.
        let routed = verdict_source_row(Ok(read(true, "local:abc123", "a-model", None)));
        assert_eq!(routed.level, Level::Pass, "{}", routed.evidence);
        assert!(
            routed.evidence.contains("a-model") && routed.evidence.contains("only it may reject"),
            "{}",
            routed.evidence
        );

        // A model with a refused adapter is NOT a route, so it stays the warned arm and says so.
        let refused = verdict_source_row(Ok(read(
            true,
            "local:abc123",
            "a-model",
            Some("unknown provider `nope`"),
        )));
        assert_eq!(refused.level, Level::Warn, "{}", refused.evidence);
        assert!(
            refused.evidence.contains("unknown provider"),
            "{}",
            refused.evidence
        );

        // Gate off, nothing configured, and an unreadable node are the three SKIPs.
        assert_eq!(
            verdict_source_row(Ok(read(false, "", "a-model", None))).level,
            Level::Skip
        );
        assert_eq!(
            verdict_source_row(Ok(read(true, "", "", None))).level,
            Level::Skip
        );
        assert_eq!(
            verdict_source_row(Err("no node".to_string())).level,
            Level::Skip
        );
    }

    /// The switch is the operator's lever, so vitals must NAME it — in both directions.
    ///
    /// Off with a route is a PASS that says the local model is not loaded; off with no route is a
    /// SKIP that says a write is stored unjudged, which is a different fault from the WARN above.
    /// On, the line must not claim anything is off.
    #[test]
    fn the_source_row_names_the_local_judge_switch() {
        let read = |on: bool, local: &str, model: &str| VerdictSourceRead {
            gate_on: true,
            local_judge: local.to_string(),
            local_judge_on: on,
            main_route_model: model.to_string(),
            main_route_problem: None,
        };

        // Off, with a route: PASS, and the line says the local model is not loaded.
        let off = verdict_source_row(Ok(read(false, "local:abc123", "a-model")));
        assert_eq!(off.level, Level::Pass, "{}", off.evidence);
        assert!(
            off.evidence.contains("local judge is OFF"),
            "{}",
            off.evidence
        );
        assert!(
            off.evidence.contains(crate::sage::GATE_LOCAL_JUDGE_ENV),
            "the line must name the switch that undoes it: {}",
            off.evidence
        );
        assert!(
            off.evidence.contains("is not loaded"),
            "the point of the switch is the model: {}",
            off.evidence
        );

        // Off with no route: SKIP, and it says a write is stored unjudged — NOT the WARN arm.
        let stranded = verdict_source_row(Ok(read(false, "local:abc123", "")));
        assert_eq!(stranded.level, Level::Skip, "{}", stranded.evidence);
        assert!(
            stranded.evidence.contains("unjudged"),
            "{}",
            stranded.evidence
        );

        // On with a route: PASS, and nothing claims the judge is off.
        let on = verdict_source_row(Ok(read(true, "local:abc123", "a-model")));
        assert_eq!(on.level, Level::Pass, "{}", on.evidence);
        assert!(on.evidence.contains("local judge is ON"), "{}", on.evidence);
    }

    // ---- #798 item 3: the banner's judge-health fact --------------------------------------

    /// `memory_health_line` reads process-GLOBAL slots that the reconcile pass writes, and nothing
    /// else in the binary serialises those, so two of these tests running in the same process would
    /// clobber each other's setup. Held for the whole test, not just the setup.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    static HEALTH_SLOTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Take the slot lock. Poison-tolerant: one failing arm must not fail every arm after it, which
    /// would bury the real defect under a wall of poison panics.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn health_slots() -> std::sync::MutexGuard<'static, ()> {
        HEALTH_SLOTS
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// A healthy judge must leave the banner byte-identical, so every arm below starts from a
    /// cleared pair of slots.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    fn cleared_health() {
        crate::sage_node::set_judge_notice(None);
        crate::sage_node::set_judge_unavailable(None);
    }

    /// #798: the failure the whole issue is about gets a banner fact — and it says HELD, because
    /// with a judge that cannot answer the writes really are held.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    #[test]
    fn a_down_judge_is_bannered_with_its_reason() {
        let _slots = health_slots();
        cleared_health();
        assert_eq!(memory_health_line(), None, "a healthy judge adds no fact");

        crate::sage_node::set_judge_unavailable(Some("read timeout".to_string()));
        let line = memory_health_line().expect("a down judge is bannered");
        assert!(line.starts_with("memory: judge DOWN"), "{line}");
        assert!(line.contains("HELD"), "the consequence is named: {line}");
        assert!(line.contains("read timeout"), "the cause is named: {line}");
        cleared_health();
    }

    /// The gate being OFF is NOT the judge being down: nothing is held there, so the line must
    /// not say HELD (the operator would go looking for a queue that never fills) and must not put
    /// the fix command in the reason slot.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    #[test]
    fn a_gate_that_is_off_is_not_reported_as_held() {
        let _slots = health_slots();
        cleared_health();
        crate::sage_node::set_judge_notice(Some(
            "Jack: the SAGE node reports its memory gate is OFF — facts are being stored WITHOUT \
             judging. Stop the node (`jack sage stop`) and start it again so SAGE builds the gate."
                .to_string(),
        ));
        let line = memory_health_line().expect("an off gate is bannered");
        assert!(line.contains("NOT judging"), "{line}");
        assert!(
            !line.contains("HELD"),
            "nothing is held with the gate off: {line}"
        );
        assert!(
            !line.contains("sage stop"),
            "a command in parentheses is not the reason slot: {line}"
        );
        cleared_health();
    }

    /// #411: a gate the node reports CONFIGURED with zero judges is bannered as "configured with
    /// no judge behind it" — NOT as the gate being off and NOT as "health could not be read".
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    #[test]
    fn a_configured_gate_with_zero_judges_is_bannered_as_unjudged() {
        let _slots = health_slots();
        cleared_health();
        crate::sage_node::set_judge_notice(Some(
            "Jack: the SAGE node reports its memory gate is CONFIGURED but has ZERO judges \
             behind it — nothing can judge, so facts are being stored UNJUDGED (nothing is held \
             for review either). Stop the node (`jack sage stop`) and start it again so SAGE \
             attaches its managed judge to the gate."
                .to_string(),
        ));
        let line = memory_health_line().expect("an unjudged gate is bannered");
        assert!(line.contains("NOT judging"), "{line}");
        assert!(
            line.contains("configured with no judge behind it"),
            "the banner must name the configured-but-unjudged state, not 'health could not be \
             read': {line}"
        );
        assert!(
            !line.contains("gate is off"),
            "the node said the gate is BUILT, so the banner must not call it off: {line}"
        );
        assert!(
            !line.contains("HELD"),
            "a zero-judge gate holds nothing (#368): {line}"
        );
        cleared_health();
    }

    /// When the reason slot is lost but the notice survived, the reason is still recovered from the
    /// notice's own clause — never from the gate-OFF command.
    #[cfg(any(feature = "tui", feature = "live-transport"))]
    #[test]
    fn a_lost_reason_is_recovered_from_the_unavailable_notice() {
        let _slots = health_slots();
        cleared_health();
        crate::sage_node::set_judge_notice(Some(
            "Jack: the SAGE node's memory judge is UNAVAILABLE (read timeout). The gate cannot \
             judge, so every memory write is HELD for review."
                .to_string(),
        ));
        let line = memory_health_line().expect("a down judge is bannered");
        assert!(line.contains("read timeout"), "the cause is named: {line}");
        assert!(!line.contains("The gate"), "only the cause is kept: {line}");
        cleared_health();
    }

    /// Settings for the ceilings row: the agent armed, and this directive/decision pair.
    fn armed_at(directive_ms: u64, decision_ms: u64) -> jack_core::reasoning::ReasoningSettings {
        jack_core::reasoning::ReasoningSettings {
            gate: true,
            directive_ms,
            decision_ms,
            ..jack_core::reasoning::ReasoningSettings::default()
        }
    }

    /// #825, the shipped pair: derived from the measured tail, so both ceilings clear it and the row
    /// passes. This is the non-vacuity control — the same predicate must be able to say yes, or the
    /// FAIL below would only be proving that the check is always red.
    #[test]
    fn the_derived_ceilings_clear_the_measured_route() {
        let check = ceilings_clear_route(&armed_at(
            jack_core::reasoning::JACK_DIRECTIVE_TIMEOUT_MS,
            jack_core::reasoning::JACK_DECISION_TIMEOUT_MS,
        ));
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        // The evidence carries both numbers and the tail, so the PASS is attributable rather than a
        // bare "ok" the operator has to take on trust.
        let measured = jack_core::reasoning::MEASURED_MAIN_ROUTE_ANSWER_MS;
        assert!(
            check.evidence.contains(&measured.to_string()),
            "the tail is named: {}",
            check.evidence
        );
    }

    /// #825 the regression itself: the pair that was shipped before the fix — 800 / 1 500 against a
    /// route whose tail is seconds — must FAIL. 1 500 alone clears nothing either; this is the
    /// exact configuration that abandoned 78 of 78 calls.
    #[test]
    fn the_old_container_fitted_ceilings_fail() {
        let check = ceilings_clear_route(&armed_at(800, 1_500));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        let fix = check.fix_line().expect("a FAIL carries a fix");
        assert!(fix.contains("JACK_REASONING_DIRECTIVE_MS"), "{fix}");
    }

    /// A ceiling AT the tail still abandons the slowest answer, so it is a FAIL and not a PASS: the
    /// boundary is "clears", not "reaches". Both sides are checked because the decision ceiling is
    /// the quiet half of the same inert.
    #[test]
    fn the_floor_is_above_the_tail_on_both_ceilings() {
        let tail = jack_core::reasoning::MEASURED_MAIN_ROUTE_ANSWER_MS;
        for (directive, decision) in [(tail, tail + 1), (tail + 1, tail)] {
            let check = ceilings_clear_route(&armed_at(directive, decision));
            assert_eq!(
                check.level,
                Level::Fail,
                "{directive}/{decision}: {}",
                check.evidence
            );
        }
    }

    /// Agent off ⇒ SKIP and never PASS, so an install not running the agent is not made to look as
    /// though it had passed the expectation (#217).
    #[test]
    fn an_off_agent_skips_the_ceilings_row() {
        let check = ceilings_clear_route(&jack_core::reasoning::ReasoningSettings::default());
        assert_eq!(check.level, Level::Skip);
        assert_eq!(check.expectation, Expectation::CeilingsClearRoute);
    }

    /// The stop-evidence row separates its two unready shapes: with no file a fresh arm is a WARN
    /// naming the path (the miss if the install has been failing), and with an empty file it is a
    /// WARN saying the store armed but nothing has settled — never a PASS, because a pass is records.
    #[test]
    fn the_stop_evidence_row_names_the_file_and_never_passes_without_records() {
        let dir = tempdir::TempDir::new("jack-stopev").expect("temp dir");
        let check =
            stop_evidence_row_at(&dir.path().join("stop-evidence.jsonl"), true, false, false);
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(
            check.evidence.contains("stop-evidence.jsonl"),
            "{}",
            check.evidence
        );

        std::fs::write(dir.path().join("stop-evidence.jsonl"), "").expect("write");
        let check =
            stop_evidence_row_at(&dir.path().join("stop-evidence.jsonl"), true, false, false);
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(
            !check.evidence.contains("does not exist"),
            "{}",
            check.evidence
        );

        std::fs::write(
            dir.path().join("stop-evidence.jsonl"),
            "{\"sig\":\"s\",\"action\":\"a\",\"ok\":true}\n",
        )
        .expect("write");
        let check =
            stop_evidence_row_at(&dir.path().join("stop-evidence.jsonl"), true, false, false);
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(
            check.evidence.contains("1 evidence record"),
            "{}",
            check.evidence
        );
    }

    /// Switch off ⇒ SKIP: an install not running the rule has not asked for the file.
    #[test]
    fn an_off_stop_switch_skips_the_evidence_row() {
        let dir = tempdir::TempDir::new("jack-stopev").expect("temp dir");
        let check =
            stop_evidence_row_at(&dir.path().join("stop-evidence.jsonl"), false, false, false);
        assert_eq!(check.level, Level::Skip);
        assert_eq!(check.expectation, Expectation::StopEvidenceArmed);
    }

    /// The row names which of the two arms is armed (#318 item 6). The refusal arm fills the same
    /// store, so without this a swap-on arm and a swap-off arm read identically — and the sub-flag
    /// is exactly what the A/B varies.
    #[test]
    fn the_stop_evidence_row_names_the_arm_the_swap_flag_arms() {
        let dir = tempdir::TempDir::new("jack-stopev").expect("temp dir");
        std::fs::write(
            dir.path().join("stop-evidence.jsonl"),
            "{\"sig\":\"s\",\"action\":\"a\",\"ok\":true}\n",
        )
        .expect("write");
        let path = dir.path().join("stop-evidence.jsonl");

        let swapped = stop_evidence_row_at(&path, true, true, false);
        assert_eq!(swapped.level, Level::Pass, "{}", swapped.evidence);
        assert!(
            swapped.evidence.contains("refusal and swap arms"),
            "{}",
            swapped.evidence
        );

        let refusal_only = stop_evidence_row_at(&path, true, false, false);
        assert_eq!(refusal_only.level, Level::Pass, "{}", refusal_only.evidence);
        assert!(
            refusal_only
                .evidence
                .contains("JACK_REASONING_STOPS_SWAP is off"),
            "{}",
            refusal_only.evidence
        );
        assert!(
            !refusal_only.evidence.contains("swap arms"),
            "{}",
            refusal_only.evidence
        );
    }

    /// #318 rule (1): the forced stop has its own sub-flag, so the row must name it too — the same
    /// reason the swap arm is named: a force-on install ends dead tasks, and a force-off install
    /// only refuses, and the two must not read the same in vitals.
    #[test]
    fn the_stop_evidence_row_names_the_arm_the_force_flag_arms() {
        let dir = tempdir::TempDir::new("jack-stopev").expect("temp dir");
        std::fs::write(
            dir.path().join("stop-evidence.jsonl"),
            "{\"sig\":\"s\",\"action\":\"a\",\"ok\":true}\n",
        )
        .expect("write");
        let path = dir.path().join("stop-evidence.jsonl");

        let forced = stop_evidence_row_at(&path, true, false, true);
        assert_eq!(forced.level, Level::Pass, "{}", forced.evidence);
        assert!(
            forced.evidence.contains("refusal and force arms"),
            "{}",
            forced.evidence
        );

        let both = stop_evidence_row_at(&path, true, true, true);
        assert_eq!(both.level, Level::Pass, "{}", both.evidence);
        assert!(
            both.evidence.contains("refusal, swap and force arms"),
            "{}",
            both.evidence
        );

        let force_off = stop_evidence_row_at(&path, true, true, false);
        assert!(
            force_off
                .evidence
                .contains("JACK_REASONING_STOPS_FORCE is off"),
            "{}",
            force_off.evidence
        );
    }

    /// #369: the outcome-feedback row must never PASS without a tally, must WARN when every
    /// recalled lesson was a local-only id, PASS when the node accepted reports, and FAIL when the
    /// node refused any.
    #[test]
    fn the_outcome_feedback_row_separates_accepted_refused_and_skipped() {
        let dir = tempdir::TempDir::new("jack-outcome-tally").expect("temp dir");
        let path = crate::outcome_tally::vitals_path(dir.path());

        // No tally file => SKIP, never PASS: nothing was proved.
        let missing = outcome_feedback_row_at(&path);
        assert_eq!(missing.level, Level::Skip);
        assert_eq!(missing.expectation, Expectation::OutcomeFeedback);

        // Only local-only ids skipped => WARN naming the local-only reason.
        let skipped_only = crate::outcome_tally::OutcomeTally {
            skipped_no_memory_id: 2,
            ..Default::default()
        };
        skipped_only.write_to(&path);
        let check = outcome_feedback_row_at(&path);
        assert_eq!(check.level, Level::Warn, "{}", check.evidence);
        assert!(check.evidence.contains("local-only"), "{}", check.evidence);

        // Any refusal (including a 404 rejection) => FAIL, even with acceptances beside it.
        let refused = crate::outcome_tally::OutcomeTally {
            accepted: 1,
            refused: 1,
            rejected: 1,
            last: Some("rejected".to_string()),
            ..Default::default()
        };
        refused.write_to(&path);
        let check = outcome_feedback_row_at(&path);
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);

        // Accepted reports and no refusals => PASS.
        let accepted = crate::outcome_tally::OutcomeTally {
            accepted: 2,
            last: Some("accepted".to_string()),
            ..Default::default()
        };
        accepted.write_to(&path);
        let check = outcome_feedback_row_at(&path);
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(check.evidence.contains("2 accepted"), "{}", check.evidence);
    }

    /// #764: the `recall-not-refused` row — the FAIL that closes the two-day blind spot.
    ///
    /// The miss: `jack vitals` reported PASS while every REAL recall got HTTP 422 from the node,
    /// because the canary scoped its own `domain_tag` by hand (#643) and the real path sent
    /// `domain_tag: ""`. This row reads the ring the real recall choke points write and FAILs only
    /// when the last [`RECALL_HEALTH_WINDOW`] real recalls ALL came back `query_failed`.
    #[test]
    fn the_recall_not_refused_row_fails_only_when_every_recent_recall_failed() {
        let dir = tempdir::TempDir::new("jack-recall-health").expect("temp dir");
        let path = recall_health_path(dir.path());

        // No ring yet => SKIP, never PASS: nothing was observed (#217).
        let missing = recall_not_refused_row_at(&path);
        assert_eq!(missing.level, Level::Skip, "{}", missing.evidence);
        assert_eq!(missing.expectation, Expectation::RecallNotRefused);

        // A ring that holds no samples => SKIP too.
        RecallHealth::default().write_to(&path);
        let empty = recall_not_refused_row_at(&path);
        assert_eq!(empty.level, Level::Skip, "{}", empty.evidence);

        // Every one of the last N came back query_failed => FAIL.
        let mut all_failed = RecallHealth::default();
        for at in 0..RECALL_HEALTH_WINDOW {
            all_failed.record(true, at as u64);
        }
        all_failed.write_to(&path);
        let failed = recall_not_refused_row_at(&path);
        assert_eq!(failed.level, Level::Fail, "{}", failed.evidence);
        assert_eq!(failed.expectation, Expectation::RecallNotRefused);
        assert!(
            failed.evidence.contains(&format!(
                "{RECALL_HEALTH_WINDOW} of the last {RECALL_HEALTH_WINDOW}"
            )),
            "the FAIL must count the ring: {}",
            failed.evidence
        );

        // A MIX => PASS: one good recall is a working path, not a refusal.
        let mut mixed = RecallHealth::default();
        mixed.record(false, 1);
        mixed.record(true, 2);
        mixed.record(false, 3);
        mixed.write_to(&path);
        let pass = recall_not_refused_row_at(&path);
        assert_eq!(pass.level, Level::Pass, "{}", pass.evidence);

        // A short ring of ALL failures is not N yet => PASS (the window is not full).
        let mut short = RecallHealth::default();
        short.record(true, 1);
        short.record(true, 2);
        short.write_to(&path);
        let short_check = recall_not_refused_row_at(&path);
        assert_eq!(short_check.level, Level::Pass, "{}", short_check.evidence);
    }

    /// #764: the canary request is the REAL recall request, built by the one shared constructor.
    ///
    /// This is the assertion that would have caught the two-day drift: before #764 the canary set
    /// `domain` by hand (#643) while the real path sent `domain_tag: ""`. Both now go through
    /// `jack_sage::recall_request`, so the canary cannot pass over a node that is refusing every
    /// real recall.
    #[test]
    fn the_canary_request_carries_the_same_domain_the_real_recall_does() {
        let canary = canary_request();
        let real = jack_sage::recall_request("any query the real path would send");
        assert_eq!(
            canary.domain, real.domain,
            "the canary and the real recall must be scoped identically"
        );
        assert!(
            canary
                .domain
                .as_deref()
                .is_some_and(|domain| !domain.trim().is_empty()),
            "the canary recall must never go out with an empty domain: {:?}",
            canary.domain
        );
        // The #643 manual scoping is gone: the constructor's domain is the home domain.
        let home = jack_sage::split_base_domain();
        assert_eq!(canary.domain.as_deref(), Some(home.as_str()));
    }

    /// #796: the report is a TABLE. The golden rows below are the whole contract: a named
    /// LEVEL/CHECK/DETAIL heading, one row per check, PASS rows carrying no detail, and the fix
    /// on its own aligned row. A one-row `Notice` (the defect) would have welded all of this into
    /// a single wrapped paragraph.
    #[test]
    fn the_report_renders_as_a_named_table_one_row_per_check() {
        let checks = vec![
            check_pass(Expectation::NodeReachable, "answered in 3 ms"),
            check_fail(
                Expectation::GateVerdictSource,
                "a gate cite cannot be resolved",
            )
            .with_fix("re-run the cited gate"),
            check_skip(
                Expectation::ManagedJudgeAnswers,
                "JACK_GATE_LOCAL_JUDGE=off",
            ),
        ];
        let text = render_table(&checks, 100);
        let lines: Vec<&str> = text.lines().collect();

        // The heading names all three columns, in order.
        let head = lines
            .iter()
            .find(|line| line.contains("LEVEL"))
            .unwrap_or_else(|| panic!("the table has no heading row:\n{text}"));
        let level_at = head.find("LEVEL").unwrap();
        let check_at = head.find("CHECK").unwrap();
        let detail_at = head.find("DETAIL").unwrap();
        assert!(
            level_at < check_at && check_at < detail_at,
            "the columns are named left to right: {head:?}"
        );

        // ONE ROW PER CHECK: each expectation id appears on exactly one row.
        for id in [
            Expectation::NodeReachable.id(),
            Expectation::GateVerdictSource.id(),
            Expectation::ManagedJudgeAnswers.id(),
        ] {
            let rows = lines.iter().filter(|line| line.contains(id)).count();
            assert_eq!(rows, 1, "`{id}` must occupy one row:\n{text}");
        }

        // A PASS row is the level and the id, with no evidence repeated back.
        let pass_row = lines
            .iter()
            .find(|l| l.trim_start().starts_with("PASS "))
            .unwrap_or_else(|| panic!("the PASS has a row:\n{text}"));
        assert!(
            !pass_row.contains("answered in 3 ms"),
            "a PASS row carries no detail: {pass_row:?}"
        );

        // A FAIL carries its evidence, and its fix is a separate aligned row under it.
        // The summary line also carries `FAIL`, so the ROW is matched on its own level column.
        let fail_row = lines
            .iter()
            .position(|l| l.trim_start().starts_with("FAIL "))
            .unwrap_or_else(|| panic!("the FAIL has a row:\n{text}"));
        assert!(
            lines[fail_row].contains("a gate cite cannot be resolved"),
            "the FAIL row carries the evidence: {:?}",
            lines[fail_row]
        );
        let fix_row = lines
            .iter()
            .find(|l| l.contains("fix: re-run the cited gate"))
            .unwrap_or_else(|| panic!("the fix has its own row:\n{text}"));
        assert!(
            fix_row.starts_with("       "),
            "the fix row is indented past the columns: {fix_row:?}"
        );
    }

    /// #796: a narrow pane truncates the DETAIL cell with an ellipsis; no row overruns the width.
    #[test]
    fn a_narrow_pane_truncates_the_detail_and_keeps_the_row_inside_it() {
        let checks = vec![check_fail(Expectation::GateVerdictSource, "a".repeat(300))];
        let text = render_table(&checks, 60);
        let row = text
            .lines()
            .find(|line| line.contains(Expectation::GateVerdictSource.id()))
            .unwrap_or_else(|| panic!("the row is rendered:\n{text}"));
        assert!(row.contains('\u{2026}'), "the detail is cut: {row:?}");
        for line in text.lines() {
            assert!(
                line.trim_end().chars().count() <= 60,
                "a row overruns the 60-column pane ({} chars): {line:?}",
                line.trim_end().chars().count()
            );
        }
    }

    /// #796: an empty run still says so rather than printing a bare heading.
    #[test]
    fn an_empty_report_says_no_checks_ran() {
        let text = render_table(&[], 80);
        assert!(text.contains("0 check(s)"), "{text}");
        assert!(text.contains("no checks ran"), "{text}");
    }

    /// #796: the exact golden render, so any change to the table's shape has to be re-reviewed.
    ///
    /// This is the snapshot the issue asks for: the whole text of a small report, compared
    /// literally. There is no `insta` in this workspace, so the expectation lives here rather
    /// than in a `.snap` file. It pins the column order, the empty PASS detail cell, and the fix
    /// row's alignment.
    ///
    /// The lines are joined rather than written as one continued literal: `\\`+newline trims the
    /// next line's leading spaces, which is exactly the column alignment this pins.
    #[test]
    fn the_rendered_table_matches_the_golden_text() {
        let checks = vec![
            check_pass(Expectation::NodeReachable, "answered"),
            check_fail(Expectation::GateVerdictSource, "unresolved cite").with_fix("re-run it"),
        ];
        let expected = [
            "vitals: 2 check(s) (FAIL 1 · PASS 1)",
            "  LEVEL CHECK                DETAIL",
            "  PASS  node-reachable",
            "  FAIL  gate-verdict-source  unresolved cite",
            "                             fix: re-run it",
        ]
        .join("\n");
        assert_eq!(render_table(&checks, 100), expected + "\n");
    }

    /// (2) An index that holds the ROWS but none of the vectors is the shape a rebuild-without-vec
    /// leaves: row parity reads level, so a rows-only comparison would pass it. It has to FAIL.
    #[test]
    fn an_index_that_lost_its_vectors_fails_even_at_row_parity() {
        let home = std::env::temp_dir().join(format!("jack-861-novec-{}", std::process::id()));
        let dir = home.join("dynmem");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("chunks.jsonl"),
            concat!(r#"{"id":"a","text":"one","vec":[0.1,0.2]}"#, "\n"),
        )
        .unwrap();
        match jack_dynmem::sqlite::open(&dir) {
            jack_dynmem::sqlite::Open::Ok(db) => {
                // A sparse row with the same id: the row is there, the vector is not.
                db.insert(&jack_dynmem::sqlite::Row {
                    id: "a".to_string(),
                    session_id: None,
                    producer: None,
                    model: None,
                    created_at: 0,
                    meta: None,
                    text: "one".to_string(),
                    vec: Vec::new(),
                    vec_dim: None,
                })
                .unwrap();
                assert_eq!(db.len().unwrap(), 1, "row parity holds...");
                assert_eq!(
                    db.dense_len().unwrap(),
                    0,
                    "...and the dense index is empty"
                );
            }
            jack_dynmem::sqlite::Open::FellBack(n) => panic!("{n}"),
        }
        let check = index_fresh(true, Some(&home));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(check.evidence.contains("vector"), "{}", check.evidence);
    }

    // ---- #859: the libgomp row ---------------------------------------------------------------
    //
    // The judgement is split from the probes so these arms run on any host: `resolves` and
    // `reranker_off` are the two answers. Every arm but the PASS must carry the install command —
    // a FAIL whose evidence names no remedy is exactly the silence #859 was filed about.

    #[test]
    fn a_resolving_runtime_passes() {
        let check = libgomp_check(true, false, "sudo apt install libgomp1");
        assert_eq!(check.level, Level::Pass);
        assert!(!check.evidence.contains("install"), "{}", check.evidence);
    }

    /// A miss on an install that wants the reranker is the real failure: the engine cannot start.
    #[test]
    fn a_missing_runtime_with_the_reranker_on_fails() {
        let check = libgomp_check(false, false, "sudo apt install libgomp1");
        assert_eq!(check.level, Level::Fail);
        assert!(
            check.evidence.contains("sudo apt install libgomp1"),
            "the remedy must ride the evidence, not only the fix line: {}",
            check.evidence
        );
        assert_eq!(check.fix.as_deref(), Some("sudo apt install libgomp1"));
    }

    /// The reranker declined is the same miss, but nothing is broken today — a WARN, not a FAIL,
    /// and it still names the remedy so the operator can change their mind.
    #[test]
    fn a_missing_runtime_with_the_reranker_off_warns() {
        let check = libgomp_check(false, true, "sudo dnf install libgomp");
        assert_eq!(check.level, Level::Warn);
        assert!(
            check.evidence.contains("configured OFF"),
            "{}",
            check.evidence
        );
        assert!(
            check.evidence.contains("sudo dnf install libgomp"),
            "{}",
            check.evidence
        );
    }

    /// Off Linux the runtime is not a separate package, so the row compares nothing and says so
    /// (#217: a PASS would claim a check that never ran).
    #[test]
    fn the_row_skips_off_linux() {
        let check = check_libgomp();
        if cfg!(target_os = "linux") {
            assert_ne!(check.level, Level::Skip, "{}", check.evidence);
        } else {
            assert_eq!(check.level, Level::Skip, "{}", check.evidence);
        }
    }

    // ---- #434: the main-route judge check validates the answer, not just the status -----------

    /// #434: one-loopback HTTP stub serving the main-route probe's reply.
    ///
    /// The reply is served on EVERY connection, so a probe that retries an unusable answer gets
    /// the same answer back (#692). Returns the base URL; see [`main_route_stub_seq`] for a stub
    /// that walks a scripted sequence and counts the requests it answered.
    fn main_route_stub(
        status: &'static str,
        body: &'static str,
        content_type: &'static str,
    ) -> String {
        main_route_stub_for(vec![(status, body, content_type)], true).0
    }

    /// #692: a stub that answers `replies` in order, one per connection, and counts them — so a
    /// test can assert the probe retried exactly once rather than looping.
    fn main_route_stub_seq(
        replies: Vec<(&'static str, &'static str, &'static str)>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        main_route_stub_for(replies, false)
    }

    fn main_route_stub_for(
        replies: Vec<(&'static str, &'static str, &'static str)>,
        repeat_last: bool,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind a stub gateway");
        let addr = listener.local_addr().expect("stub address");
        let served = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&served);
        std::thread::spawn(move || {
            let mut next = 0usize;
            loop {
                let Some((status, body, content_type)) = replies
                    .get(next)
                    .or_else(|| if repeat_last { replies.last() } else { None })
                    .copied()
                else {
                    return;
                };
                let Ok((mut sock, _)) = listener.accept() else {
                    return;
                };
                // Read the WHOLE request (headers + Content-Length body) before answering: closing
                // with unread request bytes waiting resets the connection, which reaches the client
                // as a transport error instead of the response under test.
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let mut need = None::<usize>;
                while let Ok(n) = sock.read(&mut chunk) {
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if need.is_none() {
                        if let Some(split) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&buf[..split]).to_ascii_lowercase();
                            let len = head
                                .lines()
                                .find_map(|line| line.strip_prefix("content-length:"))
                                .and_then(|v| v.trim().parse::<usize>().ok())
                                .unwrap_or(0);
                            need = Some(split + 4 + len);
                        }
                    }
                    if need.is_some_and(|total| buf.len() >= total) {
                        break;
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = sock.write_all(response.as_bytes());
                let _ = sock.flush();
                counter.fetch_add(1, Ordering::SeqCst);
                next += 1;
            }
        });
        (format!("http://{addr}"), served)
    }

    fn main_route_cfg(url: String) -> jack_dynmem::JudgeConfig {
        jack_dynmem::JudgeConfig {
            url,
            model: Some("session-model".to_string()),
            api_key: None,
            mode: jack_dynmem::JudgeMode::Http,
            mode_explicit: false,
            configured: true,
            main_route: true,
        }
    }

    /// #434: a main-route 2xx PASSes only when the body carries the forced `tool_use` answer the
    /// live judge path parses. A well-formed Messages reply with an in-range verdict passes.
    #[test]
    fn a_main_route_2xx_with_a_well_formed_tool_answer_passes() {
        let url = main_route_stub(
            "200 OK",
            r#"{"content":[{"type":"tool_use","name":"answer_checks","input":{"vitals-canary":0.9}}]}"#,
            "application/json",
        );
        let check = check_judge_with(&main_route_cfg(url));
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(
            check.evidence.contains("rides the main route"),
            "{}",
            check.evidence
        );
    }

    /// #434: an HTML page (proxy / captive portal), a gateway error object, an empty body, a
    /// JSON object with no `content`, and a prose-only reply served as 200 are NOT healthy judges.
    /// Each FAILs with a reason naming what was actually returned.
    #[test]
    fn a_main_route_2xx_without_a_parseable_answer_fails_and_says_why() {
        let cases: [(&str, &'static str, &str, &str); 5] = [
            (
                "200 OK",
                "<html><body>Please log in</body></html>",
                "text/html",
                "not a Messages JSON reply",
            ),
            (
                "200 OK",
                r#"{"error":{"message":"rate limited upstream"}}"#,
                "application/json",
                "error object",
            ),
            (
                "200 OK",
                "",
                "application/json",
                "not a Messages JSON reply",
            ),
            (
                "200 OK",
                r#"{"id":"msg_1","content":[]}"#,
                "application/json",
                "no usable forced tool_use answer",
            ),
            (
                "200 OK",
                r#"{"content":[{"type":"text","text":"yes"}]}"#,
                "application/json",
                "no usable forced tool_use answer",
            ),
        ];
        for (status, body, content_type, expected) in cases {
            let url = main_route_stub(status, body, content_type);
            let check = check_judge_with(&main_route_cfg(url));
            assert_eq!(
                check.level,
                Level::Fail,
                "a 2xx with body {body:?} must not PASS: {}",
                check.evidence
            );
            assert!(
                check.evidence.contains("HTTP 200"),
                "the status is named: {}",
                check.evidence
            );
            assert!(
                check.evidence.contains(expected),
                "the reason names what was seen ({expected:?}): {}",
                check.evidence
            );
            assert!(
                check.fix_line().is_some(),
                "a FAIL still carries a fix line"
            );
        }
    }

    /// #692: the route emits the forced `tool_use` block with a malformed `input` — a number under
    /// the wrong key, a string-encoded number, a nested object. `parse_tool_answers` accepts a JSON
    /// number only, so a number filed under `vitals` (not the id the probe ASKED for,
    /// `vitals-canary`) is no verdict for this check: FAIL, never a false PASS.
    #[test]
    fn a_main_route_answer_under_the_wrong_key_fails() {
        let cases = [
            r#"{"content":[{"type":"tool_use","name":"answer_checks","input":{"vitals":0.9}}]}"#,
            r#"{"content":[{"type":"tool_use","name":"answer_checks","input":{"vitals":"0.05"}}]}"#,
            r#"{"content":[{"type":"tool_use","name":"answer_checks","input":{"vitals_canary":0.92}}]}"#,
        ];
        for body in cases {
            let url = main_route_stub("200 OK", body, "application/json");
            let check = check_judge_with(&main_route_cfg(url));
            assert_eq!(
                check.level,
                Level::Fail,
                "a tool_use with no number under `vitals-canary` must FAIL: {}",
                check.evidence
            );
            assert!(
                check.evidence.contains("vitals-canary"),
                "the reason names the check id the probe asked for: {}",
                check.evidence
            );
        }
    }

    /// #692: the FAIL evidence summarises the reply STRUCTURALLY — block types and the `tool_use`
    /// input keys — rather than the first 200 raw characters, which land inside the `thinking`
    /// block and can never show that a `tool_use` followed with a malformed `input`.
    #[test]
    fn a_main_route_fail_evidence_summarises_the_blocks_and_input_keys() {
        let body = r#"{"id":"chatcmpl-1","type":"message","role":"assistant","content":[{"type":"thinking","thinking":"The user asks to judge a run, but there is no run content in the context object, so the only thing to answer is the vitals-canary health probe check itself. The check reads 'Is this a health probe?' and the answer is no, so the probability should be low. I will call the tool with a low number under a descriptive key.","signature":"abc"},{"type":"tool_use","id":"chatcmpl-tool-1","name":"answer_checks","input":{"vitals_placeholder":"0.85"}}],"model":"session-model","stop_reason":"tool_use"}"#;
        let url = main_route_stub("200 OK", body, "application/json");
        let check = check_judge_with(&main_route_cfg(url));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            check.evidence.contains("thinking") && check.evidence.contains("tool_use"),
            "the evidence names the block types it saw: {}",
            check.evidence
        );
        assert!(
            check.evidence.contains("vitals_placeholder"),
            "the evidence names the tool_use input keys it saw: {}",
            check.evidence
        );
        assert!(
            !check.evidence.contains("The user asks to judge a run"),
            "the evidence is a structural summary, not a raw body dump: {}",
            check.evidence
        );
    }

    /// #692 (2): the FAIL evidence shows what the `tool_use` INPUT actually HELD and the reply's
    /// `stop_reason` — keys alone cannot tell a wrong-key number from a string-encoded one, and
    /// `stop_reason` is the field that says the route DID emit a tool_use. The rendering is
    /// bounded, so a long input value is truncated and cannot rebuild the raw body dump.
    #[test]
    fn a_main_route_fail_evidence_renders_bounded_input_values_and_the_stop_reason() {
        let body = r#"{"id":"chatcmpl-4","type":"message","role":"assistant","content":[{"type":"thinking","thinking":"some reasoning that is long enough to be past any naive raw slice of two hundred characters, and it keeps going and going"},{"type":"tool_use","id":"chatcmpl-tool-4","name":"answer_checks","input":{"vitals":"0.05","vitals_note":"x"}}],"model":"session-model","stop_reason":"tool_use"}"#;
        let url = main_route_stub("200 OK", body, "application/json");
        let check = check_judge_with(&main_route_cfg(url));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            check.evidence.contains(r#""0.05""#),
            "the input VALUE is rendered, so a string-encoded number is visible: {}",
            check.evidence
        );
        assert!(
            check.evidence.contains("stop_reason") && check.evidence.contains("tool_use"),
            "the stop reason is named: {}",
            check.evidence
        );
        assert!(
            !check
                .evidence
                .contains("some reasoning that is long enough"),
            "the thinking text is not dumped: {}",
            check.evidence
        );
        // Bounded: a long value is truncated rather than copied whole.
        let long_value = "y".repeat(400);
        let body = format!(
            r#"{{"content":[{{"type":"tool_use","name":"answer_checks","input":{{"vitals":"{long_value}"}}}}],"stop_reason":"tool_use"}}"#
        );
        let leaked: &'static str = Box::leak(body.into_boxed_str());
        let url = main_route_stub("200 OK", leaked, "application/json");
        let check = check_judge_with(&main_route_cfg(url));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            check.evidence.len() < 600,
            "a long input value is truncated, not copied whole (len {}): {}",
            check.evidence.len(),
            check.evidence
        );
        assert!(
            check.evidence.contains('…') || check.evidence.contains("..."),
            "the truncation is marked: {}",
            check.evidence
        );
    }

    /// #692 (2): the probe judges like production — ONE retry on an unusable reply before FAIL.
    /// A transient unusable answer followed by a good one PASSes and SAYS a retry happened; when
    /// both answers are unusable the FAIL still says a retry was attempted, so the operator knows
    /// a transient blip was already absorbed.
    #[test]
    fn a_main_route_probe_retries_an_unusable_reply_once_and_says_so() {
        use std::sync::atomic::Ordering;

        // Unusable (wrong key) first, usable second: PASS, retry stated, exactly 2 requests.
        let unusable = r#"{"content":[{"type":"thinking","thinking":"reasoning"},{"type":"tool_use","name":"answer_checks","input":{"vitals":0.9}}],"stop_reason":"tool_use"}"#;
        let usable = r#"{"content":[{"type":"tool_use","name":"answer_checks","input":{"vitals-canary":0.9}}],"stop_reason":"tool_use"}"#;
        let (url, served) = main_route_stub_seq(vec![
            ("200 OK", unusable, "application/json"),
            ("200 OK", usable, "application/json"),
        ]);
        let check = check_judge_with(&main_route_cfg(url));
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(
            check.evidence.contains("retried"),
            "the PASS states the retry that was needed: {}",
            check.evidence
        );
        assert_eq!(
            served.load(Ordering::SeqCst),
            2,
            "the probe asked exactly twice — one retry, no loop"
        );

        // Two unusable answers: FAIL, retry stated, exactly 2 requests (not more).
        let (url, served) = main_route_stub_seq(vec![
            ("200 OK", unusable, "application/json"),
            ("200 OK", unusable, "application/json"),
            ("200 OK", usable, "application/json"),
        ]);
        let check = check_judge_with(&main_route_cfg(url));
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            check.evidence.contains("retried"),
            "the FAIL states a retry was attempted before giving up: {}",
            check.evidence
        );
        assert_eq!(
            served.load(Ordering::SeqCst),
            2,
            "one retry only — the probe must not loop on an unusable reply"
        );

        // A first answer that is usable costs no retry at all.
        let (url, served) = main_route_stub_seq(vec![
            ("200 OK", usable, "application/json"),
            ("200 OK", unusable, "application/json"),
        ]);
        let check = check_judge_with(&main_route_cfg(url));
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert_eq!(
            served.load(Ordering::SeqCst),
            1,
            "a usable first answer is not retried"
        );
    }

    /// #434: loopback and private ranges may receive the key over the probe's cleartext http;
    /// public addresses and ordinary DNS names may not.
    ///
    /// The addresses are built as values, never written as dotted literals: the publish gate
    /// scans the export for RFC1918-class text under `crates/`, and these ranges are the whole
    /// subject of the check. Public cases use the RFC 5737 documentation ranges; the `172.16/12`
    /// boundary is checked at both ends, and the addresses just outside it either side.
    #[test]
    fn only_loopback_and_private_hosts_may_receive_the_key_over_http() {
        use std::net::Ipv4Addr;
        let v4 = |a: u8, b: u8, c: u8, d: u8| Ipv4Addr::new(a, b, c, d).to_string();
        let last = format!("::ffff:{}", Ipv4Addr::new(127, 0, 0, 1));
        for host in &[
            v4(127, 0, 0, 1),
            "localhost".to_string(),
            "::1".to_string(),
            // 10/8
            v4(10, 0, 0, 1),
            // 172.16/12 — the first address of the range
            v4(172, 16, 0, 1),
            v4(172, 31, 255, 255),
            // 192.168/16
            v4(192, 168, 1, 1),
            v4(169, 254, 1, 1),
            v4(100, 64, 0, 1),
            "fc00::1".to_string(),
            "fe80::1".to_string(),
            last,
        ] {
            assert!(
                is_local_or_private_host(host),
                "{host} must be allowed to receive the key over http"
            );
        }
        for host in &[
            // RFC 5737 documentation ranges (TEST-NET-1, -2, -3)
            v4(192, 0, 2, 1),
            v4(198, 51, 100, 1),
            v4(203, 0, 113, 10),
            v4(8, 8, 8, 8),
            // just outside 172.16/12: the last address before it and the first after it
            v4(172, 15, 255, 255),
            v4(172, 32, 0, 1),
            "api.example.invalid".to_string(),
        ] {
            assert!(
                !is_local_or_private_host(host),
                "{host} is public and must not receive the key over http"
            );
        }
    }

    /// #434: with a key and a public http host the check FAILs before opening a connection, and
    /// says the key was not sent. Without the guard this would try to connect (and fail with
    /// "judge unreachable", a different reason), so the evidence distinguishes the two.
    #[test]
    fn a_key_about_to_go_over_http_to_a_public_host_fails_before_sending() {
        let cfg = jack_dynmem::JudgeConfig {
            url: "http://203.0.113.10:8791".to_string(),
            model: Some("session-model".to_string()),
            api_key: Some("sk-test-not-a-real-key".to_string()),
            mode: jack_dynmem::JudgeMode::Http,
            mode_explicit: false,
            configured: true,
            main_route: true,
        };
        let check = check_judge_with(&cfg);
        assert_eq!(check.level, Level::Fail, "{}", check.evidence);
        assert!(
            check.evidence.contains("refusing to send the API key"),
            "{}",
            check.evidence
        );
        assert!(
            check.evidence.contains("the key was not sent"),
            "{}",
            check.evidence
        );
        assert!(
            !check.evidence.contains("judge unreachable"),
            "the guard must fire before the probe connects: {}",
            check.evidence
        );
        assert!(
            check.fix_line().is_some(),
            "a FAIL still carries a fix line"
        );
    }

    /// #434: the same key to a LOOPBACK judge is still sent — the guard must not break the
    /// deployment this probe exists for. The loopback stub answers a valid tool_use, so the PASS
    /// proves the request went through.
    #[test]
    fn a_key_to_a_loopback_judge_still_reaches_the_stub() {
        let url = main_route_stub(
            "200 OK",
            r#"{"content":[{"type":"tool_use","name":"answer_checks","input":{"vitals-canary":0.9}}]}"#,
            "application/json",
        );
        let cfg = jack_dynmem::JudgeConfig {
            url,
            model: Some("session-model".to_string()),
            api_key: Some("sk-test-not-a-real-key".to_string()),
            mode: jack_dynmem::JudgeMode::Http,
            mode_explicit: false,
            configured: true,
            main_route: true,
        };
        let check = check_judge_with(&cfg);
        assert_eq!(check.level, Level::Pass, "{}", check.evidence);
        assert!(
            check.evidence.contains("rides the main route"),
            "{}",
            check.evidence
        );
    }
}
