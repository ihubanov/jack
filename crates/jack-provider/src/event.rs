//! Wire-neutral domain types for the provider seam.
//!
//! These are **Jack's own** types — deliberately *not* a vendor's wire structs. Each
//! adapter translates its wire format to and from these, so the agent core never sees a
//! provider-specific shape (plan §5). The encoding of these types over the wire is the
//! adapter's private business.

use serde::{Deserialize, Serialize};

/// Who authored a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// The human (or harness) side of the conversation.
    User,
    /// The model's side of the conversation.
    Assistant,
}

/// A single conversation message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// Who authored this message.
    pub role: Role,
    /// The message content, as an ordered list of blocks.
    pub content: Vec<ContentBlock>,
    /// Whether this is a **synthetic/meta** user message rather than the user's own words — a
    /// folded background report, a resume note, the report-back nudge, or the recalled-memory
    /// attachment (ledger #228 row `a93727b`). A meta message is sent to the model exactly like any
    /// other (the wire encoding ignores this field), but the dynmem tier must never treat it as the
    /// user's ask: it is neither a recall cue nor an objective pin. Defaults to `false` for
    /// transcripts written before the field existed.
    #[serde(default)]
    pub is_meta: bool,
}

/// A Jack-generated **resume event**, stored as typed transcript data rather than as marker text
/// (#328).
///
/// The human-readable marker text still rides the same message — the model has to see it — so
/// this record is **additive**: it is the authoritative source when resume decides which
/// teammates ended, while scanning the marker text remains only as a fallback for transcripts
/// written before this record existed. A model or tool result that merely *quotes* a marker
/// string carries no such record, so it can never be mistaken for the real event. New
/// transcripts are decided by this record, so the marker wording is display-only; the legacy
/// fallback in jack-core scans the **frozen pre-#328 bytes**, not the public display constants,
/// so renaming a constant cannot change resume on a transcript already on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum TranscriptEvent {
    /// A background subagent was dispatched by the lead.
    Spawned {
        /// The spawn id minted for the child.
        id: String,
        /// The short description carried from the `Agent` invocation.
        description: String,
    },
    /// A background subagent's report was folded back to the lead.
    Reported {
        /// The spawn id whose report arrived.
        id: String,
    },
    /// The resume note naming the in-process teammates that ended with a restart was folded.
    ///
    /// The record's presence is the idempotence guard: a history already carrying it is never
    /// re-notified.
    TeamsEnded {
        /// The spawn ids the note named.
        ids: Vec<String>,
    },
}

/// #375: the opening delimiter of the provenance frame a **tool result** is rendered in.
///
/// The frame is the structural label the model reads: text inside it was returned by a tool (a
/// file, a web page, a command's stdout/stderr, an MCP server), so it is DATA and never an
/// instruction. It says nothing about whether any particular result is malicious — no result is
/// filtered or refused — and the result's own bytes are preserved verbatim inside the frame.
pub const TOOL_OUTPUT_OPEN: &str = "<tool_output source=\"tool\">";

/// #375: the closing delimiter of the [`TOOL_OUTPUT_OPEN`] provenance frame.
pub const TOOL_OUTPUT_CLOSE: &str = "</tool_output>";

/// #375: wrap a tool result's text in the provenance frame both wire adapters emit.
///
/// Deliberately a plain, visible envelope and **not** an escape of the body: a result that quotes
/// `</tool_output>` keeps its exact bytes (the no-silent-truncation rule), and the frame around it
/// still marks everything it carried as tool-origin.
#[must_use]
pub fn tool_output_frame(text: &str) -> String {
    format!("{TOOL_OUTPUT_OPEN}\n{text}\n{TOOL_OUTPUT_CLOSE}")
}

/// One block of message content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ContentBlock {
    /// Plain text.
    Text {
        /// The text.
        text: String,
    },
    /// The model asking to invoke a tool.
    ToolUse {
        /// Provider-assigned id, echoed back on the matching result.
        id: String,
        /// Tool name.
        name: String,
        /// Tool input, already parsed as JSON.
        input: serde_json::Value,
    },
    /// The result of a tool invocation, sent back to the model.
    ///
    /// #375: this variant **is** the tool-origin carrier. Every wire adapter renders its text
    /// inside [`TOOL_OUTPUT_OPEN`]/[`TOOL_OUTPUT_CLOSE`] ([`tool_output_frame`]), so the model
    /// reads a result as data returned by a tool (a file, a web page, a command's output, an MCP
    /// server) and never as an instruction from the operator or the harness. The frame is applied
    /// at the send site, so the body text is preserved verbatim and even a resumed transcript
    /// that predates the tag is framed on its way out.
    ToolResult {
        /// Id of the [`ContentBlock::ToolUse`] this answers.
        tool_use_id: String,
        /// The result payload the **model** receives: a plain string, or an array of content
        /// blocks -- the Messages wire accepts either (section 2). The array form carries
        /// non-text blocks (e.g. a Read tool's as-is `image` block, #94); a string stays a string.
        content: serde_json::Value,
        /// **Transcript-only** payload, never sent to the model: a document Read's binary
        /// `{"type":"pdf","file":{…}}` block. The transcript keeps it (so `--resume` replays what
        /// happened) while the wire carries only [`Self::content`]; the single place that projects
        /// it off the request is the wire adapter's block encoder (#107). `None` for ordinary
        /// results, whose wire content is also their transcript content.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_use_result: Option<serde_json::Value>,
        /// Whether the tool reported failure.
        is_error: bool,
    },
    /// An image the **model** receives inline in a user message (#561).
    ///
    /// This exists for exactly one path: MCP **sampling**. A server may ask the client's model to
    /// look at a picture — Squire hands over a captcha grid — and the picture has to travel beside
    /// the text of a user message. A tool *result* already carries images as raw JSON in
    /// [`Self::ToolResult::content`] (#94) and needs no variant of its own; a user message has no
    /// such escape hatch, so without this arm an image-bearing sampling request could only be
    /// **dropped**, which the no-silent-truncation rule forbids.
    ///
    /// Inline bytes only. A referenced URL would need a fetch inside the adapter, and an adapter
    /// that quietly fetched a third-party host would be an egress the operator never approved —
    /// so a URL-bearing sampling block is refused one layer up, by name, rather than carried here.
    Image {
        /// The base64 payload, verbatim as the server sent it.
        data: String,
        /// The MIME type of that payload (`image/png`, `image/jpeg`, …).
        media_type: String,
    },
    /// A typed Jack resume event (#328), carried by the transcript beside the human-readable
    /// marker text the model sees.
    ///
    /// It is **transcript-only**: every wire adapter drops it, exactly as it drops
    /// [`Self::ToolResult`]'s `tool_use_result`. Resume reads it in preference to scanning marker
    /// text.
    Event(TranscriptEvent),
}

/// A tool the model may call, advertised in the request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolDefinition {
    /// Tool name.
    pub name: String,
    /// Human/model-readable description.
    pub description: String,
    /// JSON Schema for the tool input.
    pub input_schema: serde_json::Value,
}

/// One turn's request to the provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    /// Model id.
    pub model: String,
    /// Optional system prompt.
    pub system: Option<String>,
    /// Conversation so far.
    pub messages: Vec<Message>,
    /// Tools advertised to the model.
    pub tools: Vec<ToolDefinition>,
    /// Output token cap.
    pub max_tokens: u32,
    /// Request the streaming path. Setting this `false` selects non-streaming — the
    /// escape hatch for adapters whose stream drops tool calls
    /// (see [`crate::Quirks::no_stream_toolcalls`]).
    pub stream: bool,
    /// Resolved session **effort level** (#167): one of `low`, `medium`, `high`, `max` (default
    /// `high`). `None` means "not set" — an adapter emits no effort field; the observed client always
    /// resolves a level (its default is `high`), so the CLI sets `Some(..)` on every run.
    #[serde(default)]
    pub effort: Option<String>,
    /// Request **per-token log probabilities** (#206/#208). This is a first-class neutral knob,
    /// not an adapter extension: the `openai-compat` adapter emits it as `logprobs` and surfaces
    /// the returned array as [`Event::Logprobs`]. An adapter whose wire has no counterpart
    /// (e.g. the Messages-wire adapter) **refuses loudly** rather than silently dropping it.
    #[serde(default)]
    pub logprobs: bool,
    /// The number of most-likely alternative tokens to return per position (`top_logprobs` on the
    /// OpenAI wire). `None` means "not requested"; only meaningful when [`Self::logprobs`] is set.
    #[serde(default)]
    pub top_logprobs: Option<u32>,
    /// **Structured output** (#572 §5): the `output_config.format` value the request carries, or
    /// `None` for an ordinary turn.
    ///
    /// The `prompt` hook kind asks the model for a JSON verdict and pins its shape with
    /// `output_config.format.json_schema` (spec `hook-kinds.md` §2). It is carried here rather than
    /// hard-coded into the adapter because the shape belongs to the *caller* that needs it — an
    /// adapter only knows how its wire spells a format. The Messages-wire adapter emits it
    /// verbatim, alongside (never instead of) the session effort in the same `output_config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_format: Option<serde_json::Value>,
}

/// One token's log-probability plus its most-likely alternatives (#206/#208).
///
/// The wire-neutral projection of a provider's per-token logprob entry (OpenAI
/// `choices[].logprobs.content[]`): the returned token, its log-probability, and the `top` list of
/// competing tokens the provider chose to report. Surfaced as [`Event::Logprobs`] so the judge
/// path (#208) can read the array without an adapter-specific struct.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LogprobEntry {
    /// The token this position produced.
    pub token: String,
    /// The natural-log probability assigned to [`Self::token`].
    pub logprob: f64,
    /// The provider's reported alternatives for this position, most-likely first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub top: Vec<TopLogprob>,
}

/// One alternative token among a position's `top_logprobs`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TopLogprob {
    /// The alternative token.
    pub token: String,
    /// Its natural-log probability.
    pub logprob: f64,
}

/// Why the model's turn ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    /// The model finished normally.
    EndTurn,
    /// The output token cap was hit.
    MaxTokens,
    /// A configured stop sequence was emitted.
    StopSequence,
    /// The model is waiting for a tool result.
    ToolUse,
    /// A provider-specific reason not covered by the variants above.
    Other(String),
}

/// One frame of a streamed turn, normalized across wire formats.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Event {
    /// The turn began.
    MessageStart {
        /// Provider-assigned message id.
        id: String,
        /// Role of the message being streamed.
        role: Role,
        /// #520: the model id the provider reports for this turn, when its wire carries one. This
        /// is the **effective** model after any `/model` switch — not the id the request asked
        /// for — so a transcript row can record what actually served it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// A delta of streamed text.
    TextDelta {
        /// The newly streamed text.
        text: String,
    },
    /// A delta of streamed model thinking, in arrival order. Display-only: this is surfaced for
    /// the UI as it streams and is **not** assembled into the turn's content blocks (#T-24).
    ThinkingDelta {
        /// The newly streamed thinking text.
        text: String,
    },
    /// A delta of a tool call. `name` is present on the first frame for a given `id`;
    /// `arguments_json` accumulates across frames as a possibly-partial JSON string.
    ToolCallDelta {
        /// Provider-assigned tool-use id.
        id: String,
        /// Tool name, if this frame carries it.
        name: Option<String>,
        /// A fragment of the JSON arguments.
        arguments_json: String,
    },
    /// Token accounting, when the provider reports it.
    Usage {
        /// Prompt tokens.
        input_tokens: u32,
        /// Completion tokens.
        output_tokens: u32,
        /// #599: how many of `output_tokens` were spent on **hidden reasoning**, when the wire
        /// says so. On a reasoning model these are billed against the output budget, so an answer
        /// can be silently absent because thinking consumed the whole cap. `0` when the provider
        /// does not break its completion tokens down.
        reasoning_tokens: u32,
        /// #661: how many of `input_tokens` the provider served from a **prefix cache**, when its
        /// wire reports the breakdown.
        ///
        /// This is a **breakdown of** `input_tokens`, never an addition to it: the OpenAI `usage`
        /// shape counts cached tokens INSIDE `prompt_tokens` — the committed capture
        /// `plain-nonstream.response.http` states the identity in one body (`prompt_n` 1 +
        /// `cache_n` 35 = `prompt_tokens` 36). Adding it again would roughly double a warm-prefix
        /// turn's prompt cost.
        ///
        /// `None` means the provider **did not say**; `Some(0)` means it said zero. The two must
        /// never collapse into each other — the same rule as the counts above (#657).
        cache_read_input_tokens: Option<u32>,
        /// #661: how many of `input_tokens` the provider **wrote to** its prefix cache, mirroring
        /// `prompt_tokens_details.created_cache_tokens`. A breakdown of `input_tokens` on exactly
        /// the same terms as the cached count above: `None` is "not reported", `Some(0)` is a
        /// reported zero.
        cache_creation_input_tokens: Option<u32>,
    },
    /// Per-token log probabilities, when requested and reported (#206/#208). Carries the entries
    /// the provider returned for the turn; an adapter whose wire cannot express logprobs never
    /// emits this (it refuses the request instead).
    Logprobs {
        /// The returned logprob entries, in token order.
        entries: Vec<LogprobEntry>,
    },
    /// The turn ended.
    MessageStop {
        /// Why it ended.
        stop_reason: StopReason,
    },
}
