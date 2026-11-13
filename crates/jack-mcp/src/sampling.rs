//! **Sampling** — the server→client model call (`sampling/createMessage`), issue #561.
//!
//! MCP lets a **server** ask the **client** to run a model call on its behalf: the server sends
//! `{"jsonrpc":"2.0","id":<n>,"method":"sampling/createMessage","params":{…}}` and the client
//! answers on the same transport. The motivating case is a browser-driving server that solves an
//! image-grid captcha: it has no vision endpoint of its own, so it hands each grid to the client's
//! model.
//!
//! # This is Jack's DESIGN, not an observation
//!
//! `docs/spec/mcp/mcp-client.md` §7 lists "server → client requests/notifications (`sampling`,
//! `roots/list`, log notifications)" under **not reproduced**: the client capability set implies
//! support and the exchange was never observed. Nothing here is a capture of the reference client.
//! The wire shapes are the published MCP specification at [`PROTOCOL_VERSION`], and every policy
//! below (who may be asked, which model answers, what happens when the model cannot see images) is
//! Jack's own decision, recorded in `docs/spec/mcp/sampling.md`.
//!
//! # The layering rule this module keeps
//!
//! `jack-mcp` cannot call a model and must not learn how. It owns the *contract* — [`SamplingHandler`]
//! — and the caller that actually has a provider implements it, exactly as `jack-dynmem`'s
//! `JudgeTransport` is implemented by whoever holds the judge. Adding a `jack-provider` or
//! `jack-core` dependency here would invert the layering (and risk a cycle), so the crate stays a
//! pure consumer of [`jack_tools`], `serde`, and `tokio`.
//!
//! # The vision probe is a seam, not a hardcoded model list (#555 does not supply it yet)
//!
//! The issue asks to "use the per-model vision probe from #555; never hardcode it". **No such
//! probe exists**: neither this branch nor `origin/main` carries a `vision_probe` /
//! `supports_vision` / `model_sees_images` symbol, and #555's merge requests are drafts that
//! define none. Rather than invent a silent model-name branch, this module defines the seam that
//! probe will fill — [`vision_support`], resolving (1) an explicit operator override, then (2) a
//! documented data table of model families whose published API accepts image blocks, then (3)
//! [`VisionSupport::Unknown`], which **fails the request** instead of answering blind.
//!
//! [`PROTOCOL_VERSION`]: crate::PROTOCOL_VERSION

use serde_json::{json, Value};

/// The JSON-RPC method a server calls to ask the client's model (`sampling/createMessage`).
///
/// Spelled once, here, and compared in the transport's inbound router — a literal in two places is
/// how a request silently stops matching.
pub const SAMPLING_METHOD: &str = "sampling/createMessage";

/// The operator override selecting whether the configured model can take image blocks (#561).
///
/// `yes`/`images` forces [`VisionSupport::Images`]; `no`/`text` forces [`VisionSupport::TextOnly`];
/// anything else (`auto`, unset, a typo) falls through to the data table, so an unreadable override
/// never silently claims vision it does not have.
pub const VISION_ENV_KEYS: &[&str] = &["JACK_SAMPLING_VISION"];

/// Model families whose **published API** accepts image content blocks in a user message.
///
/// This is a data table, not a branch on Jack's own model naming: a family is listed because its
/// vendor's documented message shape carries images, and `JACK_SAMPLING_VISION` overrides the
/// answer for any deployment the table does not know. A model that matches nothing is
/// [`VisionSupport::Unknown`], and an unknown model is **refused**, never assumed blind or blind-
/// wrongly assumed sighted.
pub const IMAGE_CAPABLE_FAMILIES: &[&str] = &[
    "claude-",
    "gpt-4o",
    "gpt-4.1",
    "gpt-5",
    "o3",
    "o4",
    "gemini-",
    "qwen2-vl",
    "qwen2.5-vl",
    "llava",
    "llama-4",
    "pixtral",
    "idefics",
];

/// Model families whose **published API** is text-only, listed so a known-blind model is refused
/// with a reason rather than merely "unknown". The same override rule applies.
pub const TEXT_ONLY_FAMILIES: &[&str] = &[
    "text-davinci",
    "gpt-3.5",
    "claude-2",
    "claude-instant",
    "mistral-7b",
];

/// Whether the configured model can receive image content blocks (#561).
///
/// Jack's own type. It exists so "we do not know" is a first class answer rather than a default
/// that silently behaves like one of the other two.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisionSupport {
    /// The model accepts image blocks; they may be forwarded.
    Images,
    /// The model is text-only; an image-bearing request must be **refused**, never downgraded.
    TextOnly,
    /// Nothing established the model's ability. Carries why, so the refusal names its cause.
    Unknown(String),
}

impl VisionSupport {
    /// Whether image blocks may be forwarded to the model.
    #[must_use]
    pub fn sees_images(&self) -> bool {
        matches!(self, Self::Images)
    }

    /// The one-line reason a refusal carries, or `None` when images are allowed.
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        match self {
            Self::Images => None,
            Self::TextOnly => Some(
                "the configured model is text-only, so image content cannot be passed to it"
                    .to_string(),
            ),
            Self::Unknown(why) => Some(format!(
                "it is not established whether the configured model accepts image content ({why}) \
                 — set JACK_SAMPLING_VISION=yes if it does, or =no to refuse without probing"
            )),
        }
    }
}

/// Resolve [`VisionSupport`] for `model` from an explicit override plus the data tables.
///
/// Pure over its inputs, so the whole decision is testable with no environment and no network. The
/// resolution order is: override, then [`IMAGE_CAPABLE_FAMILIES`], then [`TEXT_ONLY_FAMILIES`], then
/// [`VisionSupport::Unknown`].
#[must_use]
pub fn vision_support(model: &str, override_value: Option<&str>) -> VisionSupport {
    match override_value.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v == "yes" || v == "images" || v == "true" || v == "on" => {
            return VisionSupport::Images
        }
        Some(v) if v == "no" || v == "text" || v == "false" || v == "off" => {
            return VisionSupport::TextOnly
        }
        // `auto`, empty, or an unrecognised value: the table decides. An unreadable override must
        // never be read as "yes".
        _ => {}
    }
    let lower = model.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return VisionSupport::Unknown("no model is configured".to_string());
    }
    if IMAGE_CAPABLE_FAMILIES.iter().any(|f| lower.contains(f)) {
        return VisionSupport::Images;
    }
    if TEXT_ONLY_FAMILIES.iter().any(|f| lower.contains(f)) {
        return VisionSupport::TextOnly;
    }
    VisionSupport::Unknown(format!("`{model}` matches no family in the vision table"))
}

/// [`vision_support`] for `model`, reading the override from the process environment.
#[must_use]
pub fn vision_support_from_env(model: &str) -> VisionSupport {
    vision_support(model, first_set(VISION_ENV_KEYS).as_deref())
}

/// The first non-empty value among `keys`, or `None`.
///
/// Read directly rather than through `jack-config`: `jack-mcp` does not depend on it, and one
/// two-line getter is cheaper than a new crate edge.
fn first_set(keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
}

/// One content block of a sampling request or answer (MCP `SamplingMessage.content`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SamplingContent {
    /// A text block.
    Text(String),
    /// An image block, either inline base64 or a URL the model is asked to fetch.
    Image {
        /// The base64 payload, when the block is inline.
        data: Option<String>,
        /// The MIME type (`media_type` / `mimeType` on the wire, per the spec's two spellings).
        media_type: Option<String>,
        /// The image URL, when the block references one.
        url: Option<String>,
    },
}

/// Who authored one sampling message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SamplingRole {
    /// The server's prompt side.
    User,
    /// A prior assistant turn, when the server replays one.
    Assistant,
}

impl SamplingRole {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
        }
    }
}

/// One message of a `sampling/createMessage` request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingMessage {
    /// Who authored it.
    pub role: SamplingRole,
    /// Its content blocks, in order.
    pub content: Vec<SamplingContent>,
}

/// A `sampling/createMessage` request, parsed from the server's `params`.
///
/// Only the fields Jack acts on are modelled; `modelPreferences`, `stopSequences`, `temperature`
/// and `metadata` are **not honoured** (the operator's model is the one that answers — see
/// `docs/spec/mcp/sampling.md` §3), and are declared as such rather than silently approximated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingRequest {
    /// The conversation the server asked the model to continue.
    pub messages: Vec<SamplingMessage>,
    /// The server's `systemPrompt`, when it sent one.
    pub system_prompt: Option<String>,
    /// The server's `maxTokens`, when it sent one.
    pub max_tokens: Option<u32>,
    /// How many image blocks the request carries — the number the vision probe gates on.
    pub images: usize,
}

impl SamplingRequest {
    /// Parse `sampling/createMessage` params.
    ///
    /// # Errors
    ///
    /// A string naming what is unusable: no `messages`, a message with no content array, or a
    /// content block whose type is neither `text` nor `image`. A block Jack cannot carry is a
    /// **refusal**, not something to drop — dropping it would answer a question the server did not
    /// ask.
    pub fn parse(params: &Value) -> Result<Self, String> {
        let raw = params
            .get("messages")
            .and_then(Value::as_array)
            .ok_or_else(|| "`params.messages` is absent or not an array".to_string())?;
        if raw.is_empty() {
            return Err("`params.messages` is empty".to_string());
        }
        let mut messages = Vec::with_capacity(raw.len());
        let mut images = 0usize;
        for (i, message) in raw.iter().enumerate() {
            let role = match message.get("role").and_then(Value::as_str) {
                Some("user") => SamplingRole::User,
                Some("assistant") => SamplingRole::Assistant,
                other => {
                    return Err(format!(
                        "messages[{i}].role is {other:?}; expected \"user\" or \"assistant\""
                    ))
                }
            };
            let blocks = message
                .get("content")
                .and_then(Value::as_array)
                .ok_or_else(|| format!("messages[{i}].content is absent or not an array"))?;
            let mut content = Vec::with_capacity(blocks.len());
            for (j, block) in blocks.iter().enumerate() {
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => content.push(SamplingContent::Text(
                        block
                            .get("text")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string(),
                    )),
                    Some("image") => {
                        images += 1;
                        content.push(SamplingContent::Image {
                            data: block
                                .get("data")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            media_type: block
                                .get("mimeType")
                                .or_else(|| block.get("media_type"))
                                .and_then(Value::as_str)
                                .map(str::to_string),
                            url: block.get("url").and_then(Value::as_str).map(str::to_string),
                        });
                    }
                    other => {
                        return Err(format!(
                            "messages[{i}].content[{j}].type is {other:?}; this client carries \
                             only \"text\" and \"image\""
                        ))
                    }
                }
            }
            messages.push(SamplingMessage { role, content });
        }
        Ok(Self {
            messages,
            system_prompt: params
                .get("systemPrompt")
                .and_then(Value::as_str)
                .map(str::to_string),
            max_tokens: params
                .get("maxTokens")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok()),
            images,
        })
    }
}

/// The model's answer, as the handler returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SamplingResult {
    /// The model id that actually answered, echoed back to the server as `result.model`.
    pub model: String,
    /// The answer text.
    pub text: String,
    /// Why generation stopped, when the provider reported it (`endTurn` / `maxTokens`).
    pub stop_reason: Option<String>,
}

/// A refusal or failure answering `sampling/createMessage`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SamplingError {
    /// The request is legal but this client will not answer it (no vision, no handler, over
    /// budget). The message must name the cause; the server sees it verbatim.
    Refused(String),
    /// The model call itself failed.
    Failed(String),
}

impl SamplingError {
    /// The JSON-RPC error frame for this failure.
    ///
    /// The code is the JSON-RPC `internalError` (`-32603`) for both, because the MCP specification
    /// defines no sampling-specific code and inventing one would be a private extension a server
    /// could not anticipate. The **message** carries the specificity: it always begins
    /// `sampling/createMessage refused: ` or `sampling/createMessage failed: `, so a server (or a
    /// log reader) can tell a policy refusal from a call failure without guessing.
    #[must_use]
    pub fn to_rpc_error(&self) -> Value {
        let message = match self {
            Self::Refused(why) => format!("sampling/createMessage refused: {why}"),
            Self::Failed(why) => format!("sampling/createMessage failed: {why}"),
        };
        json!({ "code": -32603, "message": message })
    }
}

/// Renders the full cause, matching the message the server receives in [`to_rpc_error`].
///
/// Present so a caller can log a failure directly (`error={err}`) instead of re-deriving the
/// wording: a refusal and a call failure stay distinguishable in the operator's `--debug` line.
impl std::fmt::Display for SamplingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused(why) => write!(f, "sampling/createMessage refused: {why}"),
            Self::Failed(why) => write!(f, "sampling/createMessage failed: {why}"),
        }
    }
}

/// The seam a caller with a model implements: answer one `sampling/createMessage`.
///
/// **The caller supplies this, `jack-mcp` only calls it.** `jack-cli` installs the implementation
/// that has the session's provider, its budget, and its `--debug` sink; a test supplies a canned
/// answer. This is the `JudgeTransport` shape one crate over: a trait in the low crate, implemented
/// by whoever actually holds a provider, resolved once per session and passed by handle.
///
/// **Synchronous on purpose.** A model call is blocking work, and the transport runs the handler on
/// tokio's **blocking pool** (`spawn_blocking`) rather than inline in its read task — so a slow
/// answer cannot stall the loop that must keep correlating the tool-call responses in flight on
/// the same connection. Keeping the trait sync is what lets the implementation stay a plain
/// drain-a-stream function instead of an `async fn` over a synchronous decoder.
pub trait SamplingHandler: Send + Sync {
    /// Answer one request, or refuse with a message the server will read.
    ///
    /// # Errors
    ///
    /// [`SamplingError::Refused`] for a policy refusal (an image request the configured model
    /// cannot serve, a spent budget), [`SamplingError::Failed`] when the model call itself failed.
    fn sample(&self, request: SamplingRequest) -> Result<SamplingResult, SamplingError>;
}

/// The process-wide handler a transport picks up when none was passed explicitly (#561).
///
/// This mirrors the debug-sink seam one crate over (`jack_provider::debug`): the layer that **has**
/// the model (jack-cli, which owns the provider, the budget and the debug file) installs once at
/// session start, and every transport spawned afterwards answers sampling through it without the
/// connect path having to thread an extra parameter through callers that never ask for one.
///
/// **First-wins and never fatal**, exactly like the debug sink: a second [`install`] is a no-op
/// returning `false`, and no installation at all is a normal state (a test probe, a session
/// launched without `live-transport`) in which a sampling request is refused by name.
static HANDLER: std::sync::OnceLock<std::sync::Arc<dyn SamplingHandler>> = std::sync::OnceLock::new();

/// Install the process-wide [`SamplingHandler`]. Returns `false` if one is already installed.
///
/// Never panics and never swaps: the first installation wins for the life of the process, so a
/// server's sampling answers can never silently change model mid-session.
pub fn install(handler: std::sync::Arc<dyn SamplingHandler>) -> bool {
    HANDLER.set(handler).is_ok()
}

/// The installed handler, if a session has installed one.
#[must_use]
pub fn installed() -> Option<std::sync::Arc<dyn SamplingHandler>> {
    HANDLER.get().cloned()
}

/// Encode a [`SamplingResult`] as the JSON-RPC `result` of `sampling/createMessage`.
///
/// The shape is the published MCP specification's `CreateMessageResult`: `{ model, role, content,
/// stopReason }` with a single `text` content block, because the answer Jack produces is text.
#[must_use]
pub fn result_frame(result: &SamplingResult) -> Value {
    let mut frame = json!({
        "model": result.model,
        "role": "assistant",
        "content": { "type": "text", "text": result.text },
    });
    if let Some(reason) = &result.stop_reason {
        frame["stopReason"] = Value::String(reason.clone());
    }
    frame
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_override_wins_over_the_table() {
        assert_eq!(vision_support("claude-sonnet-4", Some("no")), VisionSupport::TextOnly);
        assert_eq!(vision_support("gpt-3.5-turbo", Some("yes")), VisionSupport::Images);
        // An unreadable override is not "yes": the table decides.
        assert_eq!(vision_support("claude-sonnet-4", Some("maybe")), VisionSupport::Images);
        assert_eq!(
            vision_support("mystery-model", Some("maybe")),
            VisionSupport::Unknown("`mystery-model` matches no family in the vision table".into())
        );
    }

    #[test]
    fn the_table_answers_both_ways_and_unknown_stays_unknown() {
        assert_eq!(vision_support("claude-sonnet-4", None), VisionSupport::Images);
        assert_eq!(vision_support("gpt-4o-mini", None), VisionSupport::Images);
        assert_eq!(vision_support("gpt-3.5-turbo", None), VisionSupport::TextOnly);
        assert!(matches!(
            vision_support("some-local-gguf", None),
            VisionSupport::Unknown(_)
        ));
        assert!(matches!(
            vision_support("", None),
            VisionSupport::Unknown(ref why) if why.contains("no model")
        ));
    }

    #[test]
    fn unknown_refuses_with_a_reason_and_names_the_override() {
        let unknown = vision_support("some-local-gguf", None);
        assert!(!unknown.sees_images());
        let why = unknown.refusal().expect("unknown must refuse");
        assert!(why.contains("not established"), "{why}");
        assert!(why.contains("JACK_SAMPLING_VISION"), "{why}");
        assert!(VisionSupport::Images.refusal().is_none());
    }

    #[test]
    fn a_request_parses_text_and_counts_images() {
        let params = json!({
            "messages": [
                { "role": "user", "content": [
                    { "type": "text", "text": "which grid square holds the bus?" },
                    { "type": "image",
                      "data": "iVBORw0KGgo=", "mimeType": "image/png" }
                ]}
            ],
            "systemPrompt": "Solve the captcha.",
            "maxTokens": 64,
        });
        let req = SamplingRequest::parse(&params).unwrap();
        assert_eq!(req.images, 1);
        assert_eq!(req.messages.len(), 1);
        assert_eq!(req.messages[0].role, SamplingRole::User);
        assert_eq!(req.system_prompt.as_deref(), Some("Solve the captcha."));
        assert_eq!(req.max_tokens, Some(64));
        assert!(matches!(
            &req.messages[0].content[1],
            SamplingContent::Image { media_type: Some(m), .. } if m == "image/png"
        ));
    }

    #[test]
    fn an_uncarrriable_block_is_refused_not_dropped() {
        let err = SamplingRequest::parse(&json!({
            "messages": [{ "role": "user", "content": [{ "type": "audio", "data": "x" }] }]
        }))
        .unwrap_err();
        assert!(err.contains("audio"), "{err}");
        let err = SamplingRequest::parse(&json!({ "messages": [] })).unwrap_err();
        assert!(err.contains("empty"), "{err}");
        let err = SamplingRequest::parse(&json!({})).unwrap_err();
        assert!(err.contains("messages"), "{err}");
    }

    #[test]
    fn a_refusal_names_itself_and_the_cause() {
        let frame = SamplingError::Refused("the model is text-only".into()).to_rpc_error();
        assert_eq!(frame["code"], -32603);
        let message = frame["message"].as_str().unwrap();
        assert!(message.starts_with("sampling/createMessage refused: "), "{message}");
        let frame = SamplingError::Failed("HTTP 500".into()).to_rpc_error();
        assert!(frame["message"]
            .as_str()
            .unwrap()
            .starts_with("sampling/createMessage failed: "));
    }

    #[test]
    fn the_result_frame_is_the_specs_shape() {
        let frame = result_frame(&SamplingResult {
            model: "claude-sonnet-4".into(),
            text: "square 3".into(),
            stop_reason: Some("endTurn".into()),
        });
        assert_eq!(frame["role"], "assistant");
        assert_eq!(frame["content"]["type"], "text");
        assert_eq!(frame["content"]["text"], "square 3");
        assert_eq!(frame["stopReason"], "endTurn");
        assert_eq!(frame["model"], "claude-sonnet-4");
    }
}
