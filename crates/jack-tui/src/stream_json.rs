//! The **`stream-json` vocabulary** — the shapes `jack -p --output-format
//! stream-json` must emit, pinned by `docs/spec/tui/stream-json.md`
//! (#20) and its fixtures (`conformance/fixtures/tui/stream-json.jsonl`).
//!
//! This module owns only the *serialization* of that vocabulary. It reproduces **observable
//! output**, not any implementation's source: every field name, nesting, and ordering here is
//! taken from the captured fixture, not from another implementation.
//!
//! The renderer ([`crate::headless::HeadlessUi`]) maps Jack's own [`crate::UiEvent`] stream onto
//! these shapes: `system`/`init` once, an `assistant` message per turn, a terminal `result`.
//! Per-run values that the fixture shows as variable (ids, timings, token/cost counts) are
//! supplied by the caller or defaulted; only the **shape** is contractual.

use crate::StopReason;
use serde::Serialize;
use std::collections::BTreeMap;

/// One entry of `system/init`'s `mcp_servers` array.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct McpServerStatus {
    /// Server name.
    pub name: String,
    /// Connection status (reference shows `"connected"`).
    pub status: String,
}

/// One entry of `system/init`'s `plugins` array.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PluginRef {
    /// Plugin name.
    pub name: String,
    /// Filesystem path.
    pub path: String,
    /// Source descriptor (e.g. `"jack-dev@jack-local"`).
    pub source: String,
}

/// The `system`/`init` preamble — the first line of a `--print` stream.
///
/// Field names, types and **serialization order** mirror the pinned capture
/// (`docs/spec/tui/stream-json.md` §4.1).
///
/// **Absent vs empty (#155.2).** The six capability lists are `Option`:
///   * `Some([...])` — the subsystem IS present; the list may be empty (configured, nothing in it);
///   * `None`        — the subsystem is **absent / not implemented**, serialized as JSON `null`.
///
/// This is the fix for the defect that made the whole surface gap invisible: hardcoding `[]` let a
/// client read *"nothing configured"* off a product that was in fact **under-reporting a feature it
/// had** (`tools`). `[]` now means "present and empty"; `null` means "not implemented here".
#[derive(Debug, Clone, Serialize)]
pub struct SessionInit {
    /// Always `"system"`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    /// Always `"init"`.
    pub subtype: &'static str,
    /// Current working directory.
    pub cwd: String,
    /// Session id (uuid).
    pub session_id: String,
    /// Available tool names (built-ins + `mcp__<server>__<tool>`), or `None` if the tool
    /// subsystem is absent. Jack HAS tools, so a real session sets `Some`.
    pub tools: Option<Vec<String>>,
    /// Connected MCP servers, or `None` if MCP is absent.
    pub mcp_servers: Option<Vec<McpServerStatus>>,
    /// Active model id.
    pub model: String,
    /// Permission mode (reference shows `"bypassPermissions"`).
    #[serde(rename = "permissionMode")]
    pub permission_mode: String,
    /// Slash-command names — `Some(..)` since #213, when `run_interactive` began intercepting them.
    /// `None` would mean dispatch is absent; the former honest `None` is now untrue.
    pub slash_commands: Option<Vec<String>>,
    /// API-key source.
    #[serde(rename = "apiKeySource")]
    pub api_key_source: String,
    /// Build version string (Jack's own `jack <ver>`). The status-JSON KEY is Jack's
    /// (`jack_code_version`) — the vendored version key was renamed (#153 class 5).
    pub jack_code_version: String,
    /// Output style.
    pub output_style: String,
    /// Agent names, or `None` if the agent subsystem is absent.
    pub agents: Option<Vec<String>>,
    /// Skill names, or `None` if skills are absent.
    pub skills: Option<Vec<String>>,
    /// Loaded plugins, or `None` if plugins are absent (#155).
    pub plugins: Option<Vec<PluginRef>>,
    /// Event uuid.
    pub uuid: String,
    /// Messaging socket path, or `None`.
    pub messaging_socket_path: Option<String>,
    /// Fast-mode state (reference shows `"off"`).
    pub fast_mode_state: String,
}

impl SessionInit {
    /// A minimal init for a non-interactive `-p` run: the fields Jack always knows, with the
    /// reference's constant defaults for the rest (`apiKeySource: "none"`, `output_style:
    /// "default"`, `fast_mode_state: "off"`, `permissionMode: "bypassPermissions"`).
    pub fn new(
        cwd: impl Into<String>,
        session_id: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            kind: "system",
            subtype: "init",
            cwd: cwd.into(),
            session_id: session_id.into(),
            tools: None,
            mcp_servers: None,
            model: model.into(),
            permission_mode: "bypassPermissions".into(),
            slash_commands: None,
            api_key_source: "none".into(),
            // #687: the SAME stamp `jack --version` prints — version, commit sha and build date
            // (`unknown` when the build recorded none). A client that pins a build can now read it
            // off the init frame instead of shelling out to `--version`.
            jack_code_version: crate::build_stamp::build_stamp(),
            output_style: "default".into(),
            agents: None,
            skills: None,
            plugins: None,
            uuid: String::new(),
            messaging_socket_path: None,
            fast_mode_state: "off".into(),
        }
    }
}

/// One entry of an `assistant` message's `content` array.
///
/// #605: a turn that calls tools emits a `tool_use` block per call, so a harness reading the
/// stream can see the work while it happens instead of only the final text. The `Text` variant
/// serializes byte-identically to the former `TextBlock` (`{"type":"text","text":…}`), so every
/// frame pinned by `stream-json.jsonl` and §4.2 is unchanged.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
enum ContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "tool_use")]
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
}

#[derive(Debug, Clone, Serialize)]
struct AssistantUsage {
    input_tokens: u64,
    output_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
struct AssistantMessage {
    id: String,
    #[serde(rename = "type")]
    kind: &'static str,
    role: &'static str,
    content: Vec<ContentBlock>,
    model: String,
    stop_reason: Option<String>,
    stop_sequence: Option<String>,
    usage: AssistantUsage,
    context_management: Option<serde_json::Value>,
}

/// The `assistant` message event — one per turn.
#[derive(Debug, Clone, Serialize)]
pub struct AssistantEvent {
    #[serde(rename = "type")]
    kind: &'static str,
    message: AssistantMessage,
    parent_tool_use_id: Option<String>,
    session_id: String,
    uuid: String,
}

impl AssistantEvent {
    /// An assistant message carrying a single text block (the turn's accumulated text).
    pub fn text(
        text: impl Into<String>,
        model: impl Into<String>,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        Self {
            kind: "assistant",
            message: AssistantMessage {
                id: String::new(),
                kind: "message",
                role: "assistant",
                content: vec![ContentBlock::Text { text: text.into() }],
                model: model.into(),
                stop_reason: None,
                stop_sequence: None,
                usage: AssistantUsage {
                    input_tokens: 0,
                    output_tokens: 0,
                },
                context_management: None,
            },
            parent_tool_use_id: None,
            session_id: session_id.into(),
            uuid: uuid.into(),
        }
    }

    /// #605: an `assistant` frame carrying a tool call, emitted **at the call** so a harness sees
    /// the work while it runs. Without this a killed run left no record of any tool at all.
    ///
    /// The frame shape is the pinned §4.2 one with a `tool_use` content block added to the same
    /// `message.content` array — an additive block type in an existing frame, never a new frame
    /// kind, so a consumer that reads `content[].type` keeps working.
    pub fn tool_use(
        input: &serde_json::Value,
        call_id: impl Into<String>,
        name: impl Into<String>,
        model: impl Into<String>,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        Self::with_blocks(
            vec![ContentBlock::ToolUse {
                id: call_id.into(),
                name: name.into(),
                input: input.clone(),
            }],
            model,
            session_id,
            uuid,
        )
    }

    /// #605: an `assistant` frame for text the loop has already delivered, emitted as soon as the
    /// model call's text completes rather than only at turn end — so a kill between tool rounds
    /// still leaves the narrative that led there.
    pub fn text_early(
        text: impl Into<String>,
        model: impl Into<String>,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        Self::with_blocks(
            vec![ContentBlock::Text { text: text.into() }],
            model,
            session_id,
            uuid,
        )
    }

    fn with_blocks(
        content: Vec<ContentBlock>,
        model: impl Into<String>,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        Self {
            kind: "assistant",
            message: AssistantMessage {
                id: String::new(),
                kind: "message",
                role: "assistant",
                content,
                model: model.into(),
                stop_reason: None,
                stop_sequence: None,
                usage: AssistantUsage {
                    input_tokens: 0,
                    output_tokens: 0,
                },
                context_management: None,
            },
            parent_tool_use_id: None,
            session_id: session_id.into(),
            uuid: uuid.into(),
        }
    }
}

/// #612 observability: a per-inference `system` frame, so a harness can COUNT planner firings
/// without parsing the whole stream.
///
/// This is a **new `subtype` of the existing `system` frame kind**, not a new top-level `type`: the
/// pinned vocabulary (§3) already carries `system`/`init`, `system`/`hook_started` and
/// `system`/`hook_response`, so "a harness-level note about the run" is a shape a consumer already
/// handles. The two pinned captures are unaffected — neither runs with the planner armed, so
/// neither gains a line and their key sets stay byte-identical.
///
/// Why it exists (#592 note 33092): the graph trials could not tell whether the planner ever fired,
/// because nothing was emitted when it did. One frame per inference actually SPENT makes that a
/// count.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PlannerEvent {
    /// Always `"system"`.
    #[serde(rename = "type")]
    kind: &'static str,
    /// `"planner_inference"` or `"planner_stagnation"` — see the two constructors.
    subtype: &'static str,
    /// Which condition forced the inference: `frontier_branch`, `blocked`, `stagnation` or
    /// `arrival`. Absent on a stagnation frame, which reports a *signal* rather than a spend.
    #[serde(skip_serializing_if = "Option::is_none")]
    trigger: Option<String>,
    /// Ready subtasks across every unsatisfied goal at the evaluation that fired.
    ready: usize,
    /// `blocked`/`exhausted` subtasks — the work that cannot run and will not go away.
    stalled: usize,
    /// Present on a stagnation frame: consecutive no-evidence repeats that raised the signal.
    #[serde(skip_serializing_if = "Option::is_none")]
    repeats: Option<usize>,
    session_id: String,
    uuid: String,
}

/// #659: one stop-gate decision, written to the stream as it is made.
///
/// A `system` frame, the same shape [`PlannerEvent`] uses, so a trial shows WHY a turn was refused
/// while it is still running — the frame the debug log carried and the wire did not. The choices
/// are the gate's own internal spelling: the axis letter and the trace word. Nothing here borrows a
/// competitor's vocabulary, which is the wording rule this ticket was given.
#[derive(Debug, Clone, Serialize)]
pub struct StopGateEvent {
    #[serde(rename = "type")]
    kind: &'static str,
    /// Always `"stop_gate_verdict"`.
    subtype: &'static str,
    /// `A`/`B`/`C` for a content block, `U` for an unavailable judge, `-` when the decision names
    /// no axis.
    axis: String,
    /// `ok`, `block`, `confirmed`, `overturned`, `prevented`, `unjudged`, `unavailable`, `skipped`.
    decision: String,
    /// The judge's probability for the deciding axis, when one was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
    /// The enforced instruction, or the pass/skip spelling when nothing fired.
    reason: String,
    session_id: String,
    uuid: String,
}

impl StopGateEvent {
    /// One decision, as the gate reached it.
    #[must_use]
    pub fn verdict(
        axis: &str,
        decision: &str,
        score: Option<f64>,
        reason: &str,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        Self {
            kind: "system",
            subtype: "stop_gate_verdict",
            axis: axis.to_string(),
            decision: decision.to_string(),
            score,
            reason: reason.to_string(),
            session_id: session_id.into(),
            uuid: uuid.into(),
        }
    }
}

impl PlannerEvent {
    /// One planner inference was **spent**, with the trigger that caused it and the frontier counts.
    ///
    /// Emitted before the inference runs, so an inference killed mid-flight is still counted —
    /// which is exactly the case a timed-out trial needs to be diagnosable.
    pub fn inference(
        trigger: impl Into<String>,
        ready: usize,
        stalled: usize,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        Self {
            kind: "system",
            subtype: "planner_inference",
            trigger: Some(trigger.into()),
            ready,
            stalled,
            repeats: None,
            session_id: session_id.into(),
            uuid: uuid.into(),
        }
    }

    /// The §6 `Stagnation::Repeating` **transition** was observed.
    ///
    /// Deliberately a distinct subtype from [`Self::inference`]: the transition is a signal, not a
    /// spend. A stagnation the per-run bound suppresses spends no inference, and reporting it as
    /// one would make `planner_inferences` count evaluations the planner never performed.
    pub fn stagnation(
        repeats: usize,
        ready: usize,
        stalled: usize,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        Self {
            kind: "system",
            subtype: "planner_stagnation",
            trigger: None,
            ready,
            stalled,
            repeats: Some(repeats),
            session_id: session_id.into(),
            uuid: uuid.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct ServerToolUse {
    web_search_requests: u64,
    web_fetch_requests: u64,
}

#[derive(Debug, Clone, Serialize)]
struct CacheCreation {
    ephemeral_1h_input_tokens: u64,
    ephemeral_5m_input_tokens: u64,
}

#[derive(Debug, Clone, Serialize)]
struct ResultUsage {
    /// #657: `null` when the run reported no usage — the **unreported sentinel**. A number is a
    /// measurement, `null` is the absence of one, and the two must never collapse into `0`.
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    server_tool_use: ServerToolUse,
    service_tier: String,
    cache_creation: CacheCreation,
    inference_geo: String,
    iterations: Vec<serde_json::Value>,
    speed: String,
}

/// The bound a result's text is cut to before it rides a stream frame (#660).
///
/// Sized like the model-facing spill preview rather than the transcript: a frame is a line a
/// harness parses on every tool call of every trial, so its cost is paid per call, not per run.
pub const RESULT_FRAME_HEAD_BYTES: usize = 2 * 1024;
/// The tail half of the same bound. A failing command's diagnostic is as often at the end of its
/// output as at the start, so a head-only cut would hide exactly the lines a post-mortem wants.
pub const RESULT_FRAME_TAIL_BYTES: usize = 2 * 1024;

/// The elision marker written between the head and the tail. It names the count it removed, so a
/// reader of the FRAME alone can tell how much it is not seeing.
pub const RESULT_FRAME_ELISION: &str = "\n… [jack: {bytes} bytes elided] …\n";

/// Bound `text` to a head plus a tail, returning the bounded text, whether anything was removed,
/// and the TRUE byte length of the original (#660).
///
/// The original length is returned rather than recomputed by the caller because that is the number
/// a consumer needs: a 200-byte result and a 2 MB result that was cut must be distinguishable, and
/// `text.len()` after bounding says only the latter's bound.
#[must_use]
pub fn bound_result_text(text: &str) -> (String, bool, usize) {
    let total = text.len();
    let bounded = RESULT_FRAME_HEAD_BYTES + RESULT_FRAME_TAIL_BYTES;
    if total <= bounded {
        return (text.to_owned(), false, total);
    }
    // Cut on char boundaries: a frame is JSON, and a half-UTF-8 sequence would make the line
    // unparseable — the one failure mode a diagnostic frame must not have.
    let head_end = floor_char_boundary(text, RESULT_FRAME_HEAD_BYTES);
    let tail_start = ceil_char_boundary(text, total - RESULT_FRAME_TAIL_BYTES);
    let elided = total - head_end - (total - tail_start);
    let marker = RESULT_FRAME_ELISION.replace("{bytes}", &elided.to_string());
    let mut out = String::with_capacity(head_end + marker.len() + (total - tail_start));
    out.push_str(&text[..head_end]);
    out.push_str(&marker);
    out.push_str(&text[tail_start..]);
    (out, true, total)
}

/// The largest index `<= i` that is a char boundary of `s`.
fn floor_char_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// The smallest index `>= i` that is a char boundary of `s`.
fn ceil_char_boundary(s: &str, i: usize) -> usize {
    let mut i = i.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

/// A tool RESULT frame: the answer to a `tool_use` block the same stream already carried (#660).
///
/// Before this, the vocabulary had a block type for text and for an outbound tool CALL and none for
/// the RESULT, so a headless capture recorded that a command was asked for and never what came
/// back. A hand-check of 20 failed benchmark trials found no tool result in any of them, which is
/// why nothing about how a run handled failure — how many commands failed, what followed — could be
/// measured from a capture.
///
/// It is a **new top-level `type`**, which the §7 note in `docs/spec/tui/stream-json.md` recorded as
/// unpinned before this change and which this change closes. The two pinned `-p` captures gain no
/// line (neither makes a tool call), so their key sets stay byte-identical.
///
/// `output` is already bounded AND already redacted when it reaches here: bounding is
/// [`bound_result_text`], and redaction happens on the jack-cli side because this crate does not
/// depend on `jack-core` (where the scrubber lives) — a frame type must not force that edge.
///
/// `exit_code` and `timed_out` are `null`/`false` unless the tool supplied them as STRUCTURED
/// values. Bash's observed outcome object carries neither, and its failure form states the code in
/// prose; parsing a number back out of prose is the guesswork this frame exists to replace, so a
/// value the tool did not report is reported as absent rather than reconstructed.
#[derive(Debug, Clone, Serialize)]
pub struct ToolResultEvent {
    /// Always `"tool_result"`.
    #[serde(rename = "type")]
    kind: &'static str,
    /// The `tool_use` id this result answers — the join key back to the call frame.
    tool_use_id: String,
    /// Whether the tool reported failure. This is the flag a failure count is taken from.
    is_error: bool,
    /// The process exit status, when the tool reported one as data.
    exit_code: Option<i32>,
    /// Whether the tool reported that it hit its own time limit, or `null` when it reported
    /// nothing structured. `null` rather than `false` on purpose: a tool that timed out but has no
    /// flag field would otherwise be reported as "did not time out", which is a wrong claim rather
    /// than an absent one. Bash is in exactly this position today (see the type doc).
    timed_out: Option<bool>,
    /// The result text: bounded head+tail, elision marker between, redacted upstream.
    output: String,
    /// The TRUE byte length of `output` before bounding, so a cut result is visible as one.
    output_bytes: usize,
    /// Whether `output` was cut.
    output_truncated: bool,
    session_id: String,
    uuid: String,
}

impl ToolResultEvent {
    /// One result frame, with its text bounded here and its flags taken from the structured outcome.
    ///
    /// `outcome` is the tool's own result object when it has one (Bash's
    /// `{stdout, stderr, interrupted, isImage, noOutputExpected}`). Only the two keys this frame
    /// promises are read from it; a tool that supplies neither yields `null`/`false`, never a value
    /// derived from its message text.
    #[must_use]
    pub fn new(
        tool_use_id: impl Into<String>,
        text: &str,
        outcome: Option<&serde_json::Value>,
        is_error: bool,
        session_id: impl Into<String>,
        uuid: impl Into<String>,
    ) -> Self {
        let (output, output_truncated, output_bytes) = bound_result_text(text);
        Self {
            kind: "tool_result",
            tool_use_id: tool_use_id.into(),
            is_error,
            exit_code: outcome
                .and_then(|o| o.get("exitCode"))
                .and_then(serde_json::Value::as_i64)
                .map(|n| n as i32),
            timed_out: outcome
                .and_then(|o| o.get("timedOut"))
                .and_then(serde_json::Value::as_bool),
            output,
            output_bytes,
            output_truncated,
            session_id: session_id.into(),
            uuid: uuid.into(),
        }
    }
}

/// The terminal `result` event (`subtype: "success"`), emitted once per run.
///
/// Two fields are **deliberately omitted/`null` in M1** because they need pricing data Jack
/// does not have (documented gap, `docs/spec/tui/stream-json.md` §4.3 + plan §7 M1):
/// `total_cost_usd` is `null`, and `modelUsage` is omitted entirely. Nothing is fabricated.
#[derive(Debug, Clone, Serialize)]
pub struct ResultEvent {
    #[serde(rename = "type")]
    kind: &'static str,
    subtype: String,
    is_error: bool,
    duration_ms: u64,
    duration_api_ms: u64,
    num_turns: u32,
    result: String,
    stop_reason: String,
    session_id: String,
    /// `null` in M1 — no pricing table (M1 gap, not a fabricated 0).
    total_cost_usd: Option<f64>,
    usage: ResultUsage,
    /// Omitted when empty (M1) — per-model cost requires pricing Jack lacks.
    #[serde(rename = "modelUsage", skip_serializing_if = "BTreeMap::is_empty")]
    model_usage: BTreeMap<String, serde_json::Value>,
    permission_denials: Vec<serde_json::Value>,
    fast_mode_state: String,
    /// #515: the reply-language guard's counter for this run, attached by [`Self::with_language_guard`].
    ///
    /// Omitted until a caller attaches one, so every frame from a path that does not know about the
    /// guard (a test fixture, a non-CLI embedder) stays byte-identical to before. The CLI always
    /// attaches it, object or not — a reader must be able to see `checked: 0` rather than infer it.
    #[serde(skip_serializing_if = "Option::is_none")]
    language_guard: Option<serde_json::Value>,
    /// #612 observability: how many planner inferences this run actually spent, and how many worker
    /// subtask runs its pool performed — the per-run summary the TB adapter counts.
    ///
    /// Attached by [`Self::with_graph_counts`]. Omitted until a caller attaches one, so every frame
    /// from a path that does not know about the graph (a test fixture, a non-CLI embedder) stays
    /// byte-identical to before — the pinned captures gain no key. The CLI always attaches it,
    /// including `0`/`0`, because a reader must be able to SEE that no inference fired rather than
    /// infer it from an absent field.
    #[serde(skip_serializing_if = "Option::is_none")]
    graph_counts: Option<GraphCounts>,
    /// #646: how many of this turn's `Bash`/`Monitor` commands named a verification-gate switch in a
    /// write position. The gate itself is fixed for the run and no command can move it, so this is
    /// the operator's measure of how often a model TRIES — the number that separates "the behaviour
    /// went away" from "the behaviour went quiet".
    ///
    /// Attached by [`Self::with_gate_attempts`], same rule as `graph_counts`: omitted until a caller
    /// attaches one, so a pinned capture or a non-CLI embedder stays byte-identical, while the CLI
    /// always attaches it, `0` included.
    #[serde(skip_serializing_if = "Option::is_none")]
    gate_attempts: Option<u32>,
    /// #711 S2: the companion's memory duty, attached by [`Self::with_memory_duty`] on **every**
    /// CLI terminal emitter, zeros included.
    ///
    /// The activation rule the stage is graded on: a stage whose counters are zero **read as zero**,
    /// so "it never fired" cannot be mistaken for "it fired and had no effect". Omitted only when
    /// no one attaches it, which keeps a pinned capture byte-identical.
    #[serde(skip_serializing_if = "Option::is_none")]
    memory_duty: Option<MemoryDutyCounts>,
    /// #711 S3: the companion's steer stage, attached by [`Self::with_companion_steer`] on **every**
    /// CLI terminal emitter, zeros included.
    ///
    /// Same activation rule as the duty above and for a stronger reason: this stage CAN change what
    /// the model is told, so "it was armed and never fired" must be a readable zero rather than an
    /// absent key — otherwise the only way to tell an inert arm from an unarmed one is the
    /// environment, which the frame does not carry.
    #[serde(skip_serializing_if = "Option::is_none")]
    companion_steer: Option<CompanionSteerCounts>,
    /// #721 / #640: the reasoning agent's per-run directive counts, attached by
    /// [`Self::with_reasoning_directives`] when the agent is ON.
    ///
    /// Present-with-zeros when armed, ABSENT when off — the one place in this frame where the
    /// "surface the zero" rule is deliberately inverted, because here the zero would be a claim
    /// that a measurement was taken which never was. Omitted from a pinned capture for the same
    /// reason every counter above is.
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_directives: Option<DirectiveCounts>,
    /// #658: how many tool calls this run discarded because their **arguments did not parse**. The
    /// issue requires the count in the terminal frame, and it is what separates "the model never
    /// hit the fault" from "it hit it once and recovered" — a distinction the outcome vocabulary
    /// cannot express, because only the exhausted case changes the outcome.
    ///
    /// Attached by [`Self::with_malformed_tool_calls`], same rule as `graph_counts`: omitted until a
    /// caller attaches one, so a pinned capture or a non-CLI embedder stays byte-identical, while
    /// the CLI always attaches it, `0` included.
    #[serde(skip_serializing_if = "Option::is_none")]
    malformed_tool_calls: Option<u32>,
    /// #649 (A.2 rung 1): the run's **verified bit** (§13.8) and, when it is false for a reason
    /// other than "the gate refused", that reason under its own name.
    ///
    /// A turn that rung 1 of the code fallback chain PROVED with no judge able to vote CONCLUDES but
    /// is not verified: rung 1 proves the log reached the named end-state, not that the work is
    /// correct, and "a turn that was never judged is never recorded verified" (spec A.2). It cannot
    /// be inferred from `stop_reason`, which is `end_turn` for this ending exactly as it is for a
    /// judged pass — so the two facts ride the frame explicitly and a per-trial record can count
    /// "concluded unjudged" separately from both a pass and a `judge_unreachable` refusal.
    ///
    /// **Three states, and they must never collapse.** The outer `Option` says whether the key is
    /// on the wire at all; the inner one says what the run's verdict was:
    ///
    /// * `Some(Some(true))` renders `"verified": true` — judged, and it passed;
    /// * `Some(Some(false))` renders `"verified": false` — a verdict WAS reached and it was "not
    ///   verified", with `verified_reason` carrying why;
    /// * `Some(None)` renders `"verified": null` — **no verdict was reachable**: the run was cut
    ///   short before anything judged it (an outside stop, a hook refusal), and `verified_reason`
    ///   names the ending so the frame says which;
    /// * `None` omits the key. Only a caller that attaches neither builder (a fixture, a non-CLI
    ///   embedder) leaves it this way; every CLI terminal emitter now attaches one of the three.
    ///
    /// The `null` state exists because an ABSENT key read as `false` in any consumer that defaults
    /// a missing field to false, so "judged and not verified" and "no verdict was ever reached"
    /// looked identical and a timed-out trial scored as a failed one. `null` is neither `true` nor
    /// `false`, so no such consumer can read it as a verdict.
    ///
    /// Attached by [`Self::with_verified_bits`] (a real verdict) or [`Self::with_no_verdict`] (the
    /// run ended before one).
    #[serde(skip_serializing_if = "Option::is_none")]
    verified: Option<Option<bool>>,
    /// Why the run is unverified, when there is a why: a verdict's own reason, or the name of the
    /// ending that cut the run short (`interrupted_from_outside`, `hook_refusal`).
    ///
    /// [`Self::with_no_verdict`] always sets it, so the `null` state is never a bare, unexplained
    /// absence.
    #[serde(skip_serializing_if = "Option::is_none")]
    verified_reason: Option<String>,
    /// #659: the stop gate's own facts — how often it evaluated, how many refusals it handed back,
    /// what each evaluation concluded, and which ending the run reached.
    ///
    /// Attached by [`Self::with_stop_gate`] on **every** terminal emitter, `0` included. Before
    /// this, the gate's facts reached only the debug log: `gate_attempts` counts #646's
    /// gate-*switch* attempts and is no measure of a refusal, the refusal counter was never
    /// serialized, and three of the four emitters carried no `verified` key at all — so "the gate
    /// refused and spent its budget", "the judge's answer was unusable" and "the harness killed the
    /// run" all read as one shape. `decided: false` is the explicit "gate did not decide" marker.
    /// Since #663 the `verified` bit states the same fact on the terminal frame itself, in this
    /// block's ending vocabulary, so the two never disagree about which ending occurred.
    #[serde(skip_serializing_if = "Option::is_none")]
    stop_gate: Option<StopGateFacts>,
    /// #660: how many tool calls this run left UNANSWERED — a `tool_use` block went out and no
    /// `tool_result` frame came back for it.
    ///
    /// A run that ends between a call and its result is the case a capture most needs to read
    /// correctly: the call is on the wire, so without this count the missing result is
    /// indistinguishable from a result the emitter dropped or one the tool never produced. The
    /// number is what turns "the transcript looks truncated" into a measurement.
    ///
    /// Attached by [`Self::with_unanswered_calls`], same rule as `graph_counts`: the CLI always
    /// attaches it, `0` included, because a reader must be able to SEE that nothing was left
    /// unanswered rather than infer it from an absent key.
    #[serde(skip_serializing_if = "Option::is_none")]
    unanswered_calls: Option<u32>,
    /// #640: what the run counted at the done-or-continue seam — refusals, consultations, carries
    /// on and concessions. Attached by [`Self::with_done_or_continue`], same rule as the counts
    /// above: the CLI always attaches it, zeros included, because the A/B's first question is
    /// whether this choice arises at all, and an absent key cannot answer it.
    #[serde(skip_serializing_if = "Option::is_none")]
    done_or_continue: Option<serde_json::Value>,
    uuid: String,
}

/// #659: the stop gate's own summary, carried on the terminal `result` frame.
///
/// `Serialize` only, like [`GraphCounts`]: the frame is written, never parsed back.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct StopGateFacts {
    /// Whether the gate actually came to a decision. `false` is the honest answer for a run that
    /// was killed before the gate ran, and it is reported as a fact rather than by omitting the
    /// key — the whole defect #659 removes is that an absent field could not be told apart from a
    /// zero.
    decided: bool,
    /// How many times the gate evaluated a tool-free turn.
    evaluations: u32,
    /// Refusals actually handed back to the model. This is the number no frame carried before.
    refusals: u32,
    /// **#661 (B, item 4):** every evaluation this PROCESS made, across all of its prompts.
    ///
    /// `evaluations` above is one prompt's window: the loop resets it at each run's start. A
    /// background-hold trial is several prompts in one process — the opening ask, then the relay
    /// turn after the hold releases — so a frame carrying only the last prompt's numbers described
    /// a trial that had been refused twice as one that was never refused. These two keys sit beside
    /// the per-prompt block rather than replacing it: a reader who wants the trial takes the `run_`
    /// pair, and one who wants the final prompt keeps the bare pair.
    run_evaluations: u32,
    /// **#661 (B, item 4):** every refusal this process handed back, across all of its prompts.
    run_refusals: u32,
    /// One entry per evaluation, in the order they happened.
    verdicts: Vec<StopGateVerdict>,
    /// How the run ended, and why, on the gate's own terms.
    ending: String,
    /// The ending's plain-English reason when one exists.
    #[serde(skip_serializing_if = "Option::is_none")]
    ending_reason: Option<String>,
}

impl StopGateFacts {
    /// Build the summary from the numbers the run tallied.
    ///
    /// `evaluations`/`refusals` are the LAST prompt's window; `run_evaluations`/`run_refusals` are
    /// the whole process's totals (#661 B item 4). Both are passed rather than one derived from the
    /// other: on a single-prompt run they are equal, and on a multi-prompt trial only the caller
    /// knows the difference.
    // The lint is allowed rather than the signature reshaped: every argument is a distinct fact the
    // caller holds and nothing here can derive one from another, so bundling them into a parameter
    // struct would only move the same eight fields behind a name. Same call as `ResultEvent::from_run`
    // below.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub fn new(
        decided: bool,
        evaluations: u32,
        refusals: u32,
        run_evaluations: u32,
        run_refusals: u32,
        verdicts: Vec<StopGateVerdict>,
        ending: impl Into<String>,
        ending_reason: Option<String>,
    ) -> Self {
        Self {
            decided,
            evaluations,
            refusals,
            run_evaluations,
            run_refusals,
            verdicts,
            ending: ending.into(),
            ending_reason,
        }
    }

    /// The gate did not decide: the run ended before it reached a verdict. `evaluations` and
    /// `refusals` are still reported — a gate that evaluated and then had its ending taken away by
    /// an outside stop is a different fact from one that never ran.
    #[must_use]
    pub fn undecided(
        evaluations: u32,
        refusals: u32,
        run_evaluations: u32,
        run_refusals: u32,
        verdicts: Vec<StopGateVerdict>,
        ending: impl Into<String>,
        ending_reason: Option<String>,
    ) -> Self {
        Self::new(
            false,
            evaluations,
            refusals,
            run_evaluations,
            run_refusals,
            verdicts,
            ending,
            ending_reason,
        )
    }
}

/// #659: one stop-gate evaluation's verdict.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StopGateVerdict {
    /// `A`/`B`/`C` for a content block, `U` when the judge could not answer, `-` for a decision
    /// that names no axis (a skip, a code-chain conclusion).
    axis: String,
    /// One of `passed`, `refused`, `unavailable`, `overturned`, `unjudged`, `prevented`, `skipped`.
    verdict: String,
    /// The judge's probability for the deciding axis, when one was asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<f64>,
    /// The enforced instruction, or the pass/skip spelling when none fired.
    reason: String,
}

impl StopGateVerdict {
    /// One evaluation's verdict.
    #[must_use]
    pub fn new(
        axis: impl Into<String>,
        verdict: impl Into<String>,
        score: Option<f64>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            axis: axis.into(),
            verdict: verdict.into(),
            score,
            reason: reason.into(),
        }
    }
}

/// The graph observability summary a terminal `result` frame carries (#612).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct GraphCounts {
    /// Planner inferences actually spent this run.
    planner_inferences: u32,
    /// Worker subtask runs this run's pool performed; `0` on the default single-worker path.
    worker_runs: u32,
    /// The widest number of subtasks the pool executed **at the same instant**, measured, not the
    /// worker count asked for (#609). `1` is the single-executor path and `0` means no pool ran, so
    /// a linear plan reports `1` in every trial — the invariant the width change predicts.
    max_width_used: u32,
    /// #609 (3): structured writes a child attempted that its dispatch REFUSED on scope grounds.
    ///
    /// Refused at the child's dispatch — its tool runtime is what knows the paths — and tallied
    /// here so a plan that widened on a false claim, or a child that spelled a path outside its
    /// own tree, is visible rather than merely slower. Two guards feed this one number: the
    /// declared-write-set check (#609) and the tree fence (#743, #749 F6).
    ///
    /// **What zero does and does not mean** (#749 N5): it counts REFUSALS, so zero says neither
    /// guard refused anything in this run — not that no child wrote outside what it was allowed.
    /// Both guards judge the structured write tools only; a `Bash` write is judged by the
    /// permission engine and never reaches either, so a shell escape leaves this at zero.
    write_set_violations: u32,
}

impl GraphCounts {
    /// The counts as the run tallied them.
    #[must_use]
    pub fn new(
        planner_inferences: u32,
        worker_runs: u32,
        max_width_used: u32,
        write_set_violations: u32,
    ) -> Self {
        Self {
            planner_inferences,
            worker_runs,
            max_width_used,
            write_set_violations,
        }
    }
}

/// #711 S2: the companion's **memory duty** as the run tallied it.
///
/// Design §7's activation rule: a duty whose counters are all zero is a duty that never fired, and
/// that is a FINDING — so the CLI always attaches this block, zeros included, exactly as it does
/// for [`GraphCounts`]. Omitted only when a caller attaches nothing (a fixture, a non-CLI
/// embedder), so pinned captures stay byte-identical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemoryDutyCounts {
    /// Recall results the duty took ownership of, from a search the turn had already paid for.
    prefetches: u32,
    /// Cues answered from the warm set instead of a search.
    hits: u32,
    /// Times the set was cleared — a write by any agent, a new turn, or a superseded recall.
    invalidations: u32,
    /// Admission attempts that could not be answered from the set (cold, stale, no match,
    /// contended). Counted so "the set existed but never helped" is visible.
    misses: u32,
}

impl MemoryDutyCounts {
    /// The counts as the duty tallied them.
    #[must_use]
    pub fn new(prefetches: u32, hits: u32, invalidations: u32, misses: u32) -> Self {
        Self {
            prefetches,
            hits,
            invalidations,
            misses,
        }
    }

    /// Every counter zero — the honest shape of a duty that was armed and never fired.
    #[must_use]
    pub fn none() -> Self {
        Self::new(0, 0, 0, 0)
    }
}

/// #711 S3: the companion's **steer** stage as the run tallied it.
///
/// The same §7 activation rule [`MemoryDutyCounts`] follows, and it matters more here: the stage
/// writes rows into what the model is told, so an operator must be able to see that it was armed
/// and stayed quiet rather than read silence as "nobody reported it". The CLI therefore always
/// attaches this block, zeros included; only a caller that attaches nothing (a fixture, a non-CLI
/// embedder) omits it, which keeps pinned captures byte-identical.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CompanionSteerCounts {
    /// Triggers acted on **silently** — a note appended, no change of course asked for.
    advises: u32,
    /// Times the desk concluded and asked the model to change course. At most one per request.
    steers: u32,
    /// #711 S4: times mid-turn work was stopped — a child cancelled. At most one per turn, and
    /// never the lead's own answer (see `companion_steer`).
    interrupts: u32,
    /// Triggers that matched but were held back — a debounce, a repeat of the same trigger, or a
    /// request that already carried one. Counted so "the trigger fires constantly" is visible.
    suppressed: u32,
    /// #711 T2: steers spent on RE-READING a path with nothing written in between.
    ///
    /// Split out of `steers` because the two kinds of T2 waste are what the call identity exists to
    /// tell apart, and #696's step-economy measure is what they move. A `serde` default keeps an
    /// older capture, which has no such key, decoding as zero rather than failing.
    #[serde(default)]
    reread_steers: u32,
    /// #711 T2: steers spent on an identical or near-identical REPEAT of an earlier call.
    #[serde(default)]
    repeat_steers: u32,
}

impl CompanionSteerCounts {
    /// The counts as the desk tallied them.
    ///
    /// The T2 split is left at zero here and set by [`Self::with_waste`], so every existing caller
    /// and capture keeps its exact shape while the split stays opt-in.
    #[must_use]
    pub fn new(advises: u32, steers: u32, interrupts: u32, suppressed: u32) -> Self {
        Self {
            advises,
            steers,
            interrupts,
            suppressed,
            reread_steers: 0,
            repeat_steers: 0,
        }
    }

    /// Attach the #711 T2 split: `(re-read steers, repeat steers)`.
    #[must_use]
    pub fn with_waste(mut self, reread_steers: u32, repeat_steers: u32) -> Self {
        self.reread_steers = reread_steers;
        self.repeat_steers = repeat_steers;
        self
    }

    /// Every counter zero — the honest shape of a stage armed and never fired, and of one never
    /// armed at all.
    #[must_use]
    pub fn none() -> Self {
        Self::new(0, 0, 0, 0)
    }
}

/// #721 / #640: the reasoning agent's per-run **directive** counts, as the run tallied them.
///
/// This is the read-out the #640 A/B was missing. The numbers already existed, but only as fields
/// of the debug-only `jack: reasoning: turn-summary` line, which a harness that launches `jack`
/// ordinarily does not collect — so a scored trial could not tell "the agent was never armed" from
/// "it was armed and asked for nothing". On the terminal frame they are readable with no adapter
/// flags and no debug sink.
///
/// The §7 activation rule applies, and here it has two halves. When the agent is **ON** the CLI
/// always attaches this block, zeros included: an armed agent that asked for no directive must read
/// as five zeros, which is a measurement. When the agent is **OFF** the field is absent entirely,
/// because in that case nothing was measured and a zero would claim otherwise. That is why this is
/// an `Option` and not a defaulted struct — the two halves are the distinction the A/B needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct DirectiveCounts {
    /// Directive requests made, counted at dispatch exactly as `Calls::directive` is.
    asked: u32,
    /// Replies the parser made a usable instruction of — the count the activation gate reads.
    applied: u32,
    /// Replies that said `not relevant` in the grammar's own terms.
    not_relevant: u32,
    /// Replies that OPENED with `PREFER`/`AVOID` and were still unusable (#721).
    ///
    /// Behaviourally identical to `not_relevant` on purpose: both issue no proposal and neither is
    /// unanswered. The split is a MEASUREMENT, never a branch.
    malformed: u32,
    /// How many of `applied` were reached through the KIND-NAME fallback (#721 phase 2).
    ///
    /// A **subset of `applied`**, never a fifth bucket: a mapped reply IS applied, so counting it
    /// separately would double-count it. Read it as "of the directives that landed, this many
    /// needed the name translated".
    mapped: u32,
}

impl DirectiveCounts {
    /// The counts as the run tallied them.
    #[must_use]
    pub fn new(asked: u32, applied: u32, not_relevant: u32, malformed: u32, mapped: u32) -> Self {
        Self {
            asked,
            applied,
            not_relevant,
            malformed,
            mapped,
        }
    }

    /// Every counter zero — the honest shape of an agent that was armed and asked for nothing.
    #[must_use]
    pub fn none() -> Self {
        Self::new(0, 0, 0, 0, 0)
    }
}

impl ResultEvent {
    /// The terminal result for a run. `result` echoes the final assistant text; token usage
    /// comes from the caller (the assembled turn). Cost fields are left `null`/omitted (M1 gap).
    #[allow(clippy::too_many_arguments)]
    pub fn from_run(
        session_id: impl Into<String>,
        result: impl Into<String>,
        stop_reason: StopReason,
        num_turns: u32,
        duration_ms: u64,
        usage: crate::RunUsage,
        uuid: impl Into<String>,
    ) -> Self {
        Self {
            kind: "result",
            subtype: "success".into(),
            is_error: false,
            duration_ms,
            duration_api_ms: 0,
            num_turns,
            result: result.into(),
            stop_reason: stop_reason_str(stop_reason).into(),
            session_id: session_id.into(),
            total_cost_usd: None,
            usage: ResultUsage {
                // #657: a run where NO call measured anything reports `null` for every count. The
                // keys stay present so a consumer's key set is unchanged, and the value says which
                // of the two things happened. A PARTIAL total is emitted as numbers on purpose:
                // it is a real under-report, and `null` would discard the counts that were seen.
                input_tokens: usage.measured().then_some(usage.input_tokens),
                // #661: the provider's own cache breakdown, not a literal zero. A run that
                // measured nothing keeps the `null` sentinel (the `measured()` gate); a run that
                // did measure emits what it was told, and `0` only where a provider said zero.
                // These were previously hard-coded `Some(0)`, so a warm-cache reply and a
                // genuinely uncached one serialized identically.
                cache_creation_input_tokens: usage
                    .measured()
                    .then_some(usage.cache_creation_input_tokens)
                    .flatten(),
                cache_read_input_tokens: usage
                    .measured()
                    .then_some(usage.cache_read_input_tokens)
                    .flatten(),
                output_tokens: usage.measured().then_some(usage.output_tokens),
                server_tool_use: ServerToolUse {
                    web_search_requests: 0,
                    web_fetch_requests: 0,
                },
                service_tier: "standard".into(),
                cache_creation: CacheCreation {
                    ephemeral_1h_input_tokens: 0,
                    ephemeral_5m_input_tokens: 0,
                },
                inference_geo: String::new(),
                iterations: Vec::new(),
                speed: "standard".into(),
            },
            model_usage: BTreeMap::new(),
            permission_denials: Vec::new(),
            fast_mode_state: "off".into(),
            language_guard: None,
            graph_counts: None,
            gate_attempts: None,
            memory_duty: None,
            // #711 S3: omitted until a caller attaches it, exactly like the block above, so an
            // embedder that never heard of the stage emits a byte-identical frame.
            companion_steer: None,
            // #721 / #640: absent unless the agent is ON and a caller attached the counts.
            reasoning_directives: None,
            malformed_tool_calls: None,
            verified: None,
            verified_reason: None,
            stop_gate: None,
            unanswered_calls: None,
            done_or_continue: None,
            uuid: uuid.into(),
        }
    }

    /// #658: attach this run's malformed-tool-call count.
    ///
    /// Always attached by the CLI, `0` included, for the same reason `graph_counts` is: a benchmark
    /// must be able to SEE that the fault never happened rather than infer it from an absent key —
    /// the count is what separates "recovered from one bad call" from "never hit it", and only the
    /// exhausted case changes the outcome.
    #[must_use]
    pub fn with_malformed_tool_calls(mut self, calls: u32) -> Self {
        self.malformed_tool_calls = Some(calls);
        self
    }

    /// #515: attach the reply-language guard's counter to the result frame.
    #[must_use]
    pub fn with_language_guard(mut self, counter: serde_json::Value) -> Self {
        self.language_guard = Some(counter);
        self
    }

    /// #646: attach this turn's gate-switch attempt count.
    ///
    /// Always attached by the CLI, `0` included, for the same reason `graph_counts` is: a reader
    /// must be able to SEE that no command tried to move the gate rather than infer it from an
    /// absent key.
    #[must_use]
    pub fn with_gate_attempts(mut self, attempts: u32) -> Self {
        self.gate_attempts = Some(attempts);
        self
    }

    /// #711 S2: attach the companion's memory-duty counts. Always attached by the CLI, `0`s
    /// included — see [`MemoryDutyCounts`] for why the zero must be visible.
    #[must_use]
    pub fn with_memory_duty(mut self, counts: MemoryDutyCounts) -> Self {
        self.memory_duty = Some(counts);
        self
    }

    /// #711 S3: attach the companion's steer-stage counts. Always attached by the CLI, zeros
    /// included — see [`CompanionSteerCounts`] for why the zero must be visible.
    #[must_use]
    pub fn with_companion_steer(mut self, counts: CompanionSteerCounts) -> Self {
        self.companion_steer = Some(counts);
        self
    }

    /// #721 / #640: attach the reasoning agent's directive counts.
    ///
    /// Unlike the companion counters above, the CLI does NOT always call this: it passes `None`
    /// through when the agent is off, so the field stays absent. See [`DirectiveCounts`] for why
    /// the two halves of the rule point in opposite directions here.
    #[must_use]
    pub fn with_reasoning_directives(mut self, counts: Option<DirectiveCounts>) -> Self {
        self.reasoning_directives = counts;
        self
    }

    /// #649 (A.2 rung 1): attach the run's verified bit and, when the turn concluded unjudged, the
    /// reason. Always attached by the CLI, both `false` and `true`, for the same rule `graph_counts`
    /// follows: a reader must be able to SEE that a concluded turn was not verified rather than
    /// infer it from an absent key.
    ///
    /// This builder means what it always meant: a verdict WAS reached, and this is it. The "no
    /// verdict was reachable" case is [`Self::with_no_verdict`] — deliberately a separate call, so
    /// the two states cannot be confused at a call site.
    #[must_use]
    pub fn with_verified_bits(mut self, verified: bool, reason: Option<String>) -> Self {
        self.verified = Some(Some(verified));
        self.verified_reason = reason;
        self
    }

    /// Attach **no verdict**, naming the ending that cut the run short.
    ///
    /// This is the third state: the frame renders `"verified": null` with a `verified_reason`
    /// saying the run ended before anything judged it. It exists because an absent key read as
    /// `false` in any consumer that defaults a missing field to false, which made "judged and not
    /// verified" and "no verdict was ever reached" the same observation. `null` is neither, so the
    /// two can no longer collapse.
    ///
    /// `ending` uses the stop gate's own vocabulary (`interrupted_from_outside`, `hook_refusal`) —
    /// the same words [`StopGateFacts`] carries — so the frame says WHY in one vocabulary rather
    /// than inventing a parallel one.
    #[must_use]
    pub fn with_no_verdict(mut self, ending: impl Into<String>) -> Self {
        self.verified = Some(None);
        let ending = ending.into();
        self.verified_reason = Some(format!(
            "{ending}: the run ended before any verdict was reached, so nothing judged it"
        ));
        self
    }

    /// #660: attach the count of tool calls this run left unanswered.
    ///
    /// Always attached by the CLI, `0` included, for the same reason `graph_counts` is: the count
    /// is what separates "no call was left hanging" from "the capture looks short and nobody can
    /// tell why" — and a consumer must be able to read the first without inferring it.
    #[must_use]
    pub fn with_unanswered_calls(mut self, calls: u32) -> Self {
        self.unanswered_calls = Some(calls);
        self
    }

    /// #640: attach the done-or-continue counters.
    ///
    /// Always attached by the CLI, `0`/`0` included, by the "surface the zero" rule the other
    /// per-run counts follow: `raised: 0` is a measurement that the seam was never reached, which
    /// is exactly the number the measuring pass needs and cannot get from an absent key.
    #[must_use]
    pub fn with_done_or_continue(mut self, counts: serde_json::Value) -> Self {
        self.done_or_continue = Some(counts);
        self
    }

    /// #612 observability: attach the per-run graph summary — `planner_inferences` and
    /// `worker_runs` — so the TB adapter can count both from the terminal frame alone.
    ///
    /// Always attached by the CLI, including `0`/`0`: a reader must be able to see that no planner
    /// inference fired rather than infer it from an absent field (#592 note 33092 — the trials
    /// could not tell "never fired" from "not reported").
    #[must_use]
    pub fn with_graph_counts(mut self, counts: GraphCounts) -> Self {
        self.graph_counts = Some(counts);
        self
    }

    /// #659: attach the stop gate's own facts.
    ///
    /// Always attached by the CLI, on every emitter and `0` included, by the same "surface the
    /// zero, never omit" rule `graph_counts` follows. The marker matters most on the paths that
    /// carry no `verified` key at all — a killed run and a refused turn — where an absent field
    /// used to be indistinguishable from a gate that ran and passed.
    #[must_use]
    pub fn with_stop_gate(mut self, facts: StopGateFacts) -> Self {
        self.stop_gate = Some(facts);
        self
    }

    /// #680: attach the run's measured model-call time.
    ///
    /// `from_run` still defaults this to `0` so every existing caller and pinned test keeps its
    /// shape, and a caller that measured nothing is not silently given a number. A captured
    /// session on this same wire reports a REAL figure here (`duration_api_ms: 1394` against
    /// `duration_ms: 29359` in `stream-json.jsonl`), so a constant `0` made Jack's frame
    /// understate the one quantity a harness needs to separate model time from harness time.
    #[must_use]
    pub fn with_duration_api_ms(mut self, ms: u64) -> Self {
        self.duration_api_ms = ms;
        self
    }

    /// Override the terminal `subtype`, keeping `is_error` consistent with it.
    ///
    /// `from_run` builds the observed success record; a caller that KNOWS the turn was not an
    /// answer (jack-core's `TurnVerdict`, #193) must not report `"success"` for an empty turn.
    #[must_use]
    pub fn with_subtype(mut self, subtype: impl Into<String>) -> Self {
        let subtype = subtype.into();
        self.is_error = subtype != "success";
        self.subtype = subtype;
        self
    }
}

/// Serialize a `system`/`init` line to a JSON object (no trailing newline).
pub fn system_init(init: &SessionInit) -> serde_json::Result<String> {
    serde_json::to_string(init)
}

/// The terminal `stop_reason` wire string for a Jack [`StopReason`].
pub fn stop_reason_str(reason: StopReason) -> &'static str {
    match reason {
        StopReason::EndTurn => "end_turn",
        StopReason::MaxTokens => "max_tokens",
        StopReason::StopSequence => "stop_sequence",
        StopReason::ToolUse => "tool_use",
        StopReason::Interrupted => "interrupted",
        // #919: a distinct wire word, so a consumer reading `stop_reason` tells a spent allowance
        // from a defective run (`"error"`).
        StopReason::BudgetExhausted => "budget_exhausted",
        StopReason::Error => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The key set of `system/init` as pinned by the fixture (docs/spec/tui/stream-json.md §4.1).
    const INIT_KEYS: &[&str] = &[
        "type",
        "subtype",
        "cwd",
        "session_id",
        "tools",
        "mcp_servers",
        "model",
        "permissionMode",
        "slash_commands",
        "apiKeySource",
        "jack_code_version",
        "output_style",
        "agents",
        "skills",
        "plugins",
        "uuid",
        "messaging_socket_path",
        "fast_mode_state",
    ];

    #[test]
    fn init_matches_reference_key_set_and_order() {
        let init = SessionInit::new("/w", "sid", "m");
        // Order is contractual (§4.1); struct `to_string` preserves declaration order, whereas
        // `to_value` re-sorts keys (serde_json's default map). Assert order via the raw string.
        let s = serde_json::to_string(&init).unwrap();
        assert!(
            s.starts_with(r#"{"type":"system","subtype":"init","cwd":"/w","session_id":"sid","#),
            "reference field order: {s}"
        );
        // And assert the full key set is exactly the pinned set.
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        let mut got: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        got.sort();
        let mut want: Vec<String> = INIT_KEYS.iter().map(|k| (*k).to_string()).collect();
        want.sort();
        assert_eq!(got, want);
        assert_eq!(v["type"], "system");
        assert_eq!(v["subtype"], "init");
        assert_eq!(v["permissionMode"], "bypassPermissions");
        assert_eq!(v["apiKeySource"], "none");
        // #687: the frame carries the SAME build stamp `jack --version` prints — one string, one
        // source, so a client reading either learns the same build. Asserted against the function
        // rather than a literal, so the two can never drift apart.
        assert_eq!(
            v["jack_code_version"],
            crate::build_stamp::build_stamp(),
            "init frame must carry the build stamp"
        );
        // #700: the version is DERIVED (a `vX.Y.0` tag plus a commit count), so the frame no
        // longer starts with the frozen `CARGO_PKG_VERSION`. Assert the SHAPE — program name, then
        // a three-field version — so the frame still names a build without pinning a literal that
        // is supposed to move.
        let stamp = v["jack_code_version"].as_str().unwrap();
        let version = stamp
            .strip_prefix("jack ")
            .and_then(|rest| rest.split_once(' '))
            .map(|(version, _)| version)
            .unwrap_or_default();
        assert!(
            crate::version_from_tag::is_derived(version),
            "init frame stamp must name program and a derived version: {stamp}"
        );
    }

    #[test]
    fn assistant_matches_reference_shape() {
        let ev = AssistantEvent::text("hi", "m", "sid", "u");
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "assistant");
        assert_eq!(v["message"]["type"], "message");
        assert_eq!(v["message"]["role"], "assistant");
        assert_eq!(v["message"]["content"][0]["type"], "text");
        assert_eq!(v["message"]["content"][0]["text"], "hi");
        assert_eq!(v["parent_tool_use_id"], serde_json::Value::Null);
        assert_eq!(
            v["message"]["usage"]["input_tokens"], 0,
            "usage present in reference shape"
        );
    }

    #[test]
    fn tool_use_frame_adds_a_block_without_changing_the_message_shape() {
        // #605: a tool call rides an EXISTING `assistant` frame as one more content block, so
        // everything a consumer already reads (`type`, `message.role`, `session_id`) is unchanged.
        let ev = AssistantEvent::tool_use(
            &serde_json::json!({"command": "ls"}),
            "call-1",
            "Bash",
            "m",
            "sid",
            "u",
        );
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "assistant");
        assert_eq!(v["message"]["role"], "assistant");
        assert_eq!(v["message"]["content"][0]["type"], "tool_use");
        assert_eq!(v["message"]["content"][0]["id"], "call-1");
        assert_eq!(v["message"]["content"][0]["name"], "Bash");
        assert_eq!(v["message"]["content"][0]["input"]["command"], "ls");
        assert_eq!(v["session_id"], "sid");
    }

    #[test]
    fn result_matches_reference_shape_and_documents_m1_gaps() {
        let ev = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            42,
            crate::RunUsage {
                input_tokens: 10,
                output_tokens: 2,
                calls: 1,
                unreported_calls: 0,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        );
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "result");
        assert_eq!(v["subtype"], "success");
        assert_eq!(v["is_error"], false);
        assert_eq!(v["stop_reason"], "end_turn");
        assert_eq!(v["result"], "hi");
        assert_eq!(v["duration_ms"], 42);
        assert_eq!(v["usage"]["input_tokens"], 10);
        assert_eq!(v["usage"]["output_tokens"], 2);
        assert!(v["usage"]["server_tool_use"]["web_search_requests"].is_number());
        assert!(v["permission_denials"].is_array());
        // M1 gaps: no pricing surface → null cost, omitted modelUsage (not fabricated 0).
        assert_eq!(v["total_cost_usd"], serde_json::Value::Null);
        assert!(v.get("modelUsage").is_none(), "modelUsage omitted in M1");
    }

    /// #680: the terminal frame carries the run's measured model time when a caller attaches it.
    ///
    /// Before this `duration_api_ms` was a hardcoded `0` with no way to set it, so a harness read a
    /// MEASURED zero out of every run. A captured frame on the same wire reports a real figure
    /// (`duration_api_ms: 1394` beside `duration_ms: 29359`), so the constant was the gap.
    #[test]
    fn the_result_frame_reports_the_measured_api_time() {
        let stub_usage = crate::RunUsage {
            input_tokens: 10,
            output_tokens: 2,
            calls: 1,
            unreported_calls: 0,
            cache_read_input_tokens: None,
            cache_creation_input_tokens: None,
        };
        let measured = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            29_359,
            stub_usage.clone(),
            "u",
        )
        .with_duration_api_ms(1_394);
        let v = serde_json::to_value(&measured).unwrap();
        assert_eq!(v["duration_api_ms"], 1_394);
        // The two clocks stay separate: total wall time above, model time here.
        assert_eq!(v["duration_ms"], 29_359);

        // A caller that measured nothing attaches nothing, and the key keeps the honest zero
        // rather than a fabricated figure.
        let silent = ResultEvent::from_run("sid", "hi", StopReason::EndTurn, 0, 7, stub_usage, "u");
        assert_eq!(serde_json::to_value(&silent).unwrap()["duration_api_ms"], 0);
    }

    /// #657: a run that measured NOTHING says so with `null`, not `0`. Zero is a count; null is
    /// the absence of one, and the two must stay distinguishable in the frame a benchmark reads.
    #[test]
    fn an_unmeasured_run_reports_null_not_zero() {
        let ev = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            42,
            crate::RunUsage {
                input_tokens: 0,
                output_tokens: 0,
                calls: 1,
                unreported_calls: 1,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        );
        let v = serde_json::to_value(&ev).unwrap();
        // The KEYS stay present, so a consumer's key set is unchanged; only the value says which
        // of the two things happened.
        assert!(v["usage"].get("input_tokens").is_some());
        assert_eq!(v["usage"]["input_tokens"], serde_json::Value::Null);
        assert_eq!(v["usage"]["output_tokens"], serde_json::Value::Null);
    }

    /// #661: the `result` frame carries the provider's real cache breakdown, and `null` when the
    /// provider never stated one. Before this the fields were hard-coded `Some(0)`, so a warm-cache
    /// reply and a genuinely uncached one serialized identically.
    #[test]
    fn a_measured_run_emits_its_cache_breakdown_and_null_when_unreported() {
        // Warm prefix: the measured figures (issue #661 note 34620, captured SHAPE).
        let warm = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            42,
            crate::RunUsage {
                input_tokens: 31_436,
                output_tokens: 12,
                calls: 1,
                unreported_calls: 0,
                cache_read_input_tokens: Some(31_360),
                cache_creation_input_tokens: Some(0),
            },
            "u",
        );
        let v = serde_json::to_value(&warm).unwrap();
        assert_eq!(v["usage"]["cache_read_input_tokens"], 31_360);
        // A REPORTED zero is a number, not `null`.
        assert_eq!(v["usage"]["cache_creation_input_tokens"], 0);
        // The breakdown did NOT inflate the prompt count.
        assert_eq!(
            v["usage"]["input_tokens"], 31_436,
            "cache_read is a breakdown of input_tokens and must never be added to it"
        );

        // A measured run whose provider never mentioned the cache reports `null`, not `0`.
        let silent = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            42,
            crate::RunUsage {
                input_tokens: 100,
                output_tokens: 2,
                calls: 1,
                unreported_calls: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        );
        let v = serde_json::to_value(&silent).unwrap();
        assert!(
            v["usage"].get("cache_read_input_tokens").is_some(),
            "the key stays present"
        );
        assert_eq!(
            v["usage"]["cache_read_input_tokens"],
            serde_json::Value::Null,
            "unreported is null, never 0"
        );
        assert_eq!(
            v["usage"]["cache_creation_input_tokens"],
            serde_json::Value::Null
        );
    }

    /// #612: one planner inference is one frame, carrying the trigger and both frontier counts —
    /// the countable signal #592 note 33092 found missing.
    #[test]
    fn a_planner_inference_frame_names_its_trigger_and_counts() {
        let ev = PlannerEvent::inference("frontier_branch", 2, 1, "sid", "u");
        let v = serde_json::to_value(&ev).unwrap();
        // A NEW SUBTYPE of the existing `system` kind, not a new top-level type.
        assert_eq!(v["type"], "system");
        assert_eq!(v["subtype"], "planner_inference");
        assert_eq!(v["trigger"], "frontier_branch");
        assert_eq!(v["ready"], 2);
        assert_eq!(v["stalled"], 1);
        assert!(
            v.get("repeats").is_none(),
            "a spend carries no repeat count"
        );
        assert_eq!(v["session_id"], "sid");
        assert_eq!(v["uuid"], "u");
    }

    /// Every trigger spelling §3 names reaches the wire unchanged, so the adapter can match on it.
    #[test]
    fn every_planner_trigger_reaches_the_frame() {
        for trigger in ["frontier_branch", "blocked", "stagnation", "arrival"] {
            let ev = PlannerEvent::inference(trigger, 1, 0, "sid", "u");
            let v = serde_json::to_value(&ev).unwrap();
            assert_eq!(v["trigger"], trigger);
        }
    }

    /// A stagnation TRANSITION is a distinct subtype from a spend, and carries its repeat count —
    /// so counting `planner_inference` frames counts inferences, never signals.
    #[test]
    fn a_stagnation_frame_is_a_distinct_subtype_from_a_spend() {
        let ev = PlannerEvent::stagnation(3, 1, 0, "sid", "u");
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["type"], "system");
        assert_eq!(v["subtype"], "planner_stagnation");
        assert_eq!(v["repeats"], 3);
        assert!(v.get("trigger").is_none(), "a signal forces no trigger");
        assert_ne!(
            v["subtype"], "planner_inference",
            "a signal must not inflate the inference count"
        );
    }

    /// #612: the terminal `result` frame carries the per-run summary when the CLI attaches it —
    /// `0`/`0` included, so "the planner never fired" is visible rather than inferred.
    #[test]
    fn the_result_frame_reports_the_graph_counts() {
        let ev = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            2,
            10,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        )
        .with_graph_counts(GraphCounts::new(3, 7, 2, 0));
        let v = serde_json::to_value(&ev).unwrap();
        assert_eq!(v["graph_counts"]["planner_inferences"], 3);
        assert_eq!(v["graph_counts"]["worker_runs"], 7);
        assert_eq!(
            v["graph_counts"]["max_width_used"], 2,
            "the measured width rides beside the counts (#609)"
        );

        // Zero is a REPORTED zero, not an absent key.
        let idle = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            5,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        )
        .with_graph_counts(GraphCounts::new(0, 0, 0, 0));
        let iv = serde_json::to_value(&idle).unwrap();
        assert_eq!(iv["graph_counts"]["planner_inferences"], 0);
        assert_eq!(iv["graph_counts"]["worker_runs"], 0);
        assert_eq!(iv["graph_counts"]["max_width_used"], 0);
    }

    /// A caller that does not know about the graph emits a frame with no `graph_counts` key — this
    /// is what keeps the pinned captures unchanged.
    #[test]
    fn an_unattached_result_frame_gains_no_graph_counts_key() {
        let ev = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            5,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                // #661: this stub's wire states no cache breakdown.
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        );
        let v = serde_json::to_value(&ev).unwrap();
        assert!(
            v.get("graph_counts").is_none(),
            "an embedder that never attaches counts must not gain the key"
        );
    }

    /// #711 S2: the CLI attaches the duty's block on EVERY terminal frame, and an armed-but-inert
    /// duty reads as four zeroes rather than as an absent key — otherwise "the duty never fired"
    /// is indistinguishable from "no one reported it", which is the mistake §7 exists to prevent.
    #[test]
    fn the_result_frame_reports_the_memory_duty_zeros_included() {
        let spent = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            2,
            10,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        )
        .with_memory_duty(MemoryDutyCounts::new(2, 5, 1, 3));
        let v = serde_json::to_value(&spent).unwrap();
        assert_eq!(v["memory_duty"]["prefetches"], 2);
        assert_eq!(v["memory_duty"]["hits"], 5);
        assert_eq!(v["memory_duty"]["invalidations"], 1);
        assert_eq!(v["memory_duty"]["misses"], 3);

        // The activation rule itself: an armed duty that never fired keeps its block, as zeros.
        let inert = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            5,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        )
        .with_memory_duty(MemoryDutyCounts::none());
        let iv = serde_json::to_value(&inert).unwrap();
        assert_eq!(
            iv["memory_duty"]["prefetches"], 0,
            "an inert duty is a REPORTED zero, not an absent key"
        );
        assert_eq!(iv["memory_duty"]["hits"], 0);
    }

    /// #711 S3: the steer stage follows the same activation rule as the duty above — the CLI
    /// attaches its block on EVERY terminal frame, so an armed-but-inert stage reads as three
    /// zeroes and cannot be mistaken for an unreported one.
    #[test]
    fn the_result_frame_reports_the_companion_steer_zeros_included() {
        let spent = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            2,
            10,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        )
        .with_companion_steer(CompanionSteerCounts::new(4, 2, 3, 7));
        let v = serde_json::to_value(&spent).unwrap();
        assert_eq!(v["companion_steer"]["advises"], 4);
        assert_eq!(v["companion_steer"]["steers"], 2);
        // #711 S4: asserted, not merely passed — a dropped field would otherwise serialise as a
        // default and this arm would pass with the counter missing from the frame entirely.
        assert_eq!(v["companion_steer"]["interrupts"], 3);
        assert_eq!(v["companion_steer"]["suppressed"], 7);

        // The activation rule itself: an armed stage that never fired keeps its block, as zeros.
        let inert = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            5,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        )
        .with_companion_steer(CompanionSteerCounts::none());
        let iv = serde_json::to_value(&inert).unwrap();
        assert_eq!(
            iv["companion_steer"]["advises"], 0,
            "an inert stage is a REPORTED zero, not an absent key"
        );
        // and S4's counter is a reported zero too, not an omitted key: an inert interrupt stage
        // must read as zero rather than look like a pre-S4 frame.
        assert_eq!(
            iv["companion_steer"]["interrupts"], 0,
            "an inert interrupt stage is a REPORTED zero"
        );
    }

    /// And the counter-half of the same rule: an embedder that never attaches the block emits no
    /// key, so the pinned captures stay byte-identical.
    #[test]
    fn an_unattached_result_frame_gains_no_memory_duty_key() {
        let ev = ResultEvent::from_run(
            "sid",
            "hi",
            StopReason::EndTurn,
            1,
            5,
            crate::RunUsage {
                input_tokens: 1,
                output_tokens: 1,
                calls: 1,
                unreported_calls: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            "u",
        );
        let v = serde_json::to_value(&ev).unwrap();
        assert!(
            v.get("memory_duty").is_none(),
            "an embedder that never attaches the duty must not gain the key"
        );
    }
}
