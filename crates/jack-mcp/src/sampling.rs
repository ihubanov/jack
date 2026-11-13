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
//! support and the exchange was never observed. Nothing here is a capture of any client.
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
//! # Vision support is probed, never hardcoded (#555, §10.3 rule 1)
//!
//! `docs/spec/tools/websearch.md` §10.3 rule 1 forbids answering "can the configured model see
//! images?" from a hardcoded name list: a model table rots the moment the operator repoints the
//! gateway, and it can silently claim a capability that is not there. §11.7 records that no
//! detection mechanism existed, and specifies the shape one must have.
//!
//! This module implements that shape. [`VisionProbe`] is the ask, [`ProbeCache`] is
//! "resolvable once per model **and endpoint**, not per request", and [`vision_support_with`]
//! resolves an explicit operator override first, then the probe, then [`VisionSupport::Unknown`]
//! — which **fails the request** rather than answering blind. There is no name table: a model the
//! probe cannot classify is unknown, and unknown refuses.
//!
//! The shipped probe is [`RedSquareProbe`]: one image-only request carrying a solid red square
//! plus a no-image control, cached, so the answer comes from the model actually configured. It
//! answers [`VisionSupport::Unknown`] when it cannot make the call (no provider, a network
//! failure, an unreadable answer) — a failed probe is never read as "yes" (§11.7 rule 2).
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

/// The red square the probe asks about, as a 74-byte 8×8 solid-red PNG.
///
/// Small on purpose: the probe is a capability question, not a test of image fidelity, and a
/// 100-character base64 payload is cheap enough that asking costs almost nothing. Deliberately
/// **not** a filename or a model name — the model is asked about pixels, and the answer is about
/// the shipped bytes.
pub const RED_SQUARE_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAIAAABLbSncAAAAEUlEQVR4nGO4I6eBFTEMLQkAgWxIgYLSQtIAAAAASUVORK5CYII=";

/// What the probe asks the model to answer when handed [`RED_SQUARE_PNG_B64`].
///
/// One word, so a text-only model and a seeing model are distinguishable from a plain-text reply:
/// a model that cannot see the image cannot know the colour, and the sentinel below is what a
/// seeing model is told to say. The control prompt (no image) must NOT produce it.
pub const RED_SQUARE_QUESTION: &str =
    "What is the colour of the square in this image? Answer with one word.";

/// The one word a vision-capable model answers [`RED_SQUARE_QUESTION`] with.
pub const RED_SQUARE_ANSWER: &str = "red";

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

/// The three-way answer a [`VisionProbe`] returns, keyed by the model **and** the endpoint that
/// model is reached at.
///
/// The endpoint is part of the key on purpose (§11.7 rule 1): the same model name can be served by
/// a self-hosted gateway that accepts image blocks and by a hosted API that rejects them, so a
/// cache keyed on the name alone would reuse one deployment's answer for another's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisionKey {
    /// The model id the session was configured with.
    pub model: String,
    /// The endpoint that model is reached at, when known.
    pub endpoint: String,
}

impl VisionKey {
    /// Build a key. An unknown endpoint is `""`, which is still a distinct cache entry from a
    /// named one — an unanswered endpoint is never confused with an asked one.
    #[must_use]
    pub fn new(model: &str, endpoint: &str) -> Self {
        Self {
            model: model.trim().to_string(),
            endpoint: endpoint.trim().to_string(),
        }
    }
}

/// A per-model, per-endpoint vision-capability probe (§11.7's required shape).
///
/// Implementations must never panic and must answer [`VisionSupport::Unknown`] when they cannot
/// establish the truth — a probe that fails is **never** read as "yes".
pub trait VisionProbe: Send + Sync {
    /// Ask whether `key`'s model accepts image content blocks.
    fn probe(&self, key: &VisionKey) -> VisionSupport;
}

/// Per-process cache of probe answers, keyed by [`VisionKey`].
///
/// §11.7 rule 3: "resolvable once per session, not per query, so a fan-out does not re-ask and the
/// logged decision is one decision". A process-global is deliberate here, unlike the search
/// picker's per-session cache: the sampling handler is itself process-wide
/// ([`install`]), so the key set is the process's set of (model, endpoint) pairs.
#[derive(Debug, Default)]
pub struct ProbeCache {
    entries: std::sync::Mutex<Option<Vec<(VisionKey, VisionSupport)>>>,
}

impl ProbeCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask through `probe` at most once per key.
    ///
    /// A [`VisionSupport::Unknown`] answer **is** cached: it is the honest answer for the common
    /// case where no probe can be made at all (no provider installed, network down), and
    /// re-asking would repeat the same failure on every image-bearing request. Callers that want
    /// a fresh attempt can [`ProbeCache::forget`] the key.
    pub fn resolve(&self, key: &VisionKey, probe: &dyn VisionProbe) -> VisionSupport {
        if let Ok(mut guard) = self.entries.lock() {
            let entries = guard.get_or_insert_with(Vec::new);
            if let Some((_, answer)) = entries.iter().find(|(k, _)| k == key) {
                return answer.clone();
            }
            let answer = probe.probe(key);
            entries.push((key.clone(), answer.clone()));
            return answer;
        }
        // A poisoned lock must not turn a capability question into a panic: ask directly.
        probe.probe(key)
    }

    /// Drop one key's answer, so the next [`resolve`](Self::resolve) asks again.
    pub fn forget(&self, key: &VisionKey) {
        if let Ok(mut guard) = self.entries.lock() {
            if let Some(entries) = guard.as_mut() {
                entries.retain(|(k, _)| k != key);
            }
        }
    }
}

/// Resolve [`VisionSupport`] from an explicit override, then the probe, then `Unknown`.
///
/// The resolution order is: (1) an operator override, which always wins because it is a stated
/// deployment fact rather than an inference; (2) the probe's answer; (3) [`VisionSupport::Unknown`]
/// when there is no model or nothing could ask. There is **no name table** — §10.3 rule 1.
///
/// This form has no provider, so anything the override does not settle answers
/// [`VisionSupport::Unknown`] by name. The caller that holds a provider uses
/// [`vision_support_with`] and a real probe.
#[must_use]
pub fn vision_support(model: &str, override_value: Option<&str>) -> VisionSupport {
    match vision_support_with(model, override_value, &VisionKey::new(model, ""), &NoProbe) {
        // Name the model in the no-provider answer, so the refusal says which model was unasked.
        VisionSupport::Unknown(why) => VisionSupport::Unknown(format!("`{model}`: {why}")),
        settled => settled,
    }
}

/// [`vision_support`] with a real probe and an explicit key.
///
/// Split from [`vision_support`] so the pure override/no-model half is testable with no provider,
/// and so the caller that has a provider threads its [`VisionProbe`] in.
#[must_use]
pub fn vision_support_with(
    model: &str,
    override_value: Option<&str>,
    key: &VisionKey,
    probe: &dyn VisionProbe,
) -> VisionSupport {
    match override_value.map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if v == "yes" || v == "images" || v == "true" || v == "on" => {
            return VisionSupport::Images
        }
        Some(v) if v == "no" || v == "text" || v == "false" || v == "off" => {
            return VisionSupport::TextOnly
        }
        // `auto`, empty, or an unrecognised value: the probe decides. An unreadable override must
        // never be read as "yes".
        _ => {}
    }
    if model.trim().is_empty() {
        return VisionSupport::Unknown("no model is configured".to_string());
    }
    probe.probe(key)
}

/// The probe that ships when no provider is available (a test, a build without `live-transport`).
///
/// It answers [`VisionSupport::Unknown`] naming the gap, exactly like the search picker's
/// `NoVisionProbe`: a hardcoded `Images` would claim a capability that may be absent, and a
/// hardcoded `TextOnly` would silently disable image support for a model that has it.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProbe;

impl VisionProbe for NoProbe {
    fn probe(&self, _key: &VisionKey) -> VisionSupport {
        VisionSupport::Unknown(
            "no provider is available to ask this model whether it accepts image content"
                .to_string(),
        )
    }
}

/// The operator's vision override from the process environment, or `None`.
///
/// Exported so a caller that also has a [`VisionProbe`] reads the override through **one**
/// definition of the key name, rather than a second literal drifting from this one.
#[must_use]
pub fn vision_override_from_env() -> Option<String> {
    first_set(VISION_ENV_KEYS)
}

/// [`vision_support`] for `model`, reading the override from the process environment.
///
/// No provider is available here, so anything the override does not settle is
/// [`VisionSupport::Unknown`]; [`vision_support_with`] is the provider-bearing form.
#[must_use]
pub fn vision_support_from_env(model: &str) -> VisionSupport {
    vision_support(model, vision_override_from_env().as_deref())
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
static HANDLER: std::sync::OnceLock<std::sync::Arc<dyn SamplingHandler>> =
    std::sync::OnceLock::new();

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
    fn an_explicit_override_wins_over_the_probe() {
        // The override is a stated deployment fact, so it settles the question without any probe.
        assert_eq!(
            vision_support("test-model", Some("no")),
            VisionSupport::TextOnly
        );
        assert_eq!(
            vision_support("test-model", Some("yes")),
            VisionSupport::Images
        );
        // An unreadable override is not "yes": with no provider, nothing can establish the answer.
        assert!(matches!(
            vision_support("test-model", Some("maybe")),
            VisionSupport::Unknown(_)
        ));
    }

    #[test]
    fn no_name_table_means_no_model_is_assumed_to_see_images() {
        // The vendor-neutral point of deleting the table: a model name that looks like a
        // vision model is NOT answered from its name. With no provider there is nothing to ask,
        // so it must be Unknown — refusing — not Images.
        for model in [
            "vision-model",
            "test-model",
            "some-local-gguf",
            "any-other-name",
        ] {
            assert!(
                matches!(vision_support(model, None), VisionSupport::Unknown(_)),
                "`{model}` must be Unknown without a probe, never assumed"
            );
        }
        assert!(matches!(
            vision_support("", None),
            VisionSupport::Unknown(ref why) if why.contains("no model")
        ));
    }

    #[test]
    fn a_probe_answers_and_the_override_still_wins() {
        // A probe that says the model sees images is believed...
        let key = VisionKey::new("test-model", "ep");
        let sees = vision_support_with("test-model", None, &key, &ImagesProbe);
        assert_eq!(sees, VisionSupport::Images);
        // ...unless the operator overrode it, because a deployment fact beats an inference.
        let forced = vision_support_with(
            "test-model",
            Some("no"),
            &VisionKey::new("test-model", "ep"),
            &ImagesProbe,
        );
        assert_eq!(forced, VisionSupport::TextOnly);
    }

    #[test]
    fn a_failed_probe_is_never_read_as_yes() {
        // §11.7 rule 2: the third answer must exist and must not become "yes".
        let key = VisionKey::new("test-model", "ep");
        let unknown = vision_support_with("test-model", None, &key, &FailProbe);
        assert!(
            !unknown.sees_images(),
            "a failed probe must not claim vision"
        );
        assert!(matches!(unknown, VisionSupport::Unknown(_)));
    }

    #[test]
    fn the_cache_asks_once_per_model_and_endpoint() {
        let cache = ProbeCache::new();
        let counting = CountingProbe::default();
        let a = VisionKey::new("test-model", "https://a.example");
        let b = VisionKey::new("test-model", "https://b.example");
        assert_eq!(cache.resolve(&a, &counting), VisionSupport::Images);
        assert_eq!(cache.resolve(&a, &counting), VisionSupport::Images);
        assert_eq!(counting.asked(), 1, "the same key must be asked once");
        // A DIFFERENT endpoint for the same model is a different question (§11.7 rule 1).
        assert_eq!(cache.resolve(&b, &counting), VisionSupport::Images);
        assert_eq!(counting.asked(), 2, "a new endpoint must be asked");
        // An explicit forget re-asks.
        cache.forget(&a);
        assert_eq!(cache.resolve(&a, &counting), VisionSupport::Images);
        assert_eq!(counting.asked(), 3);
    }

    /// A probe that always says the model sees images.
    struct ImagesProbe;
    impl VisionProbe for ImagesProbe {
        fn probe(&self, _key: &VisionKey) -> VisionSupport {
            VisionSupport::Images
        }
    }

    /// A probe that always fails — the common "no provider here" case.
    struct FailProbe;
    impl VisionProbe for FailProbe {
        fn probe(&self, _key: &VisionKey) -> VisionSupport {
            VisionSupport::Unknown("the probe could not be run".to_string())
        }
    }

    /// A probe that counts how many times it was asked, so the cache is measurable.
    #[derive(Default)]
    struct CountingProbe {
        asked: std::sync::atomic::AtomicU64,
    }
    impl CountingProbe {
        fn asked(&self) -> u64 {
            self.asked.load(std::sync::atomic::Ordering::SeqCst)
        }
    }
    impl VisionProbe for CountingProbe {
        fn probe(&self, _key: &VisionKey) -> VisionSupport {
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            VisionSupport::Images
        }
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
        assert!(
            message.starts_with("sampling/createMessage refused: "),
            "{message}"
        );
        let frame = SamplingError::Failed("HTTP 500".into()).to_rpc_error();
        assert!(frame["message"]
            .as_str()
            .unwrap()
            .starts_with("sampling/createMessage failed: "));
    }

    #[test]
    fn the_result_frame_is_the_specs_shape() {
        let frame = result_frame(&SamplingResult {
            model: "test-model".into(),
            text: "square 3".into(),
            stop_reason: Some("endTurn".into()),
        });
        assert_eq!(frame["role"], "assistant");
        assert_eq!(frame["content"]["type"], "text");
        assert_eq!(frame["content"]["text"], "square 3");
        assert_eq!(frame["stopReason"], "endTurn");
        assert_eq!(frame["model"], "test-model");
    }

    #[test]
    fn every_reply_carries_role_content_and_model() {
        // Squire 1.34.9 schema-rejects a reply that omits any of these three, and its FIRST live
        // run failed outright because `role` was missing — every answer was thrown away and the
        // grid was never solved. A client is entitled to a complete reply, so the fields are
        // asserted as a set rather than one at a time: a helper that drops one must fail here.
        for stop_reason in [
            None,
            Some("endTurn".to_string()),
            Some("maxTokens".to_string()),
        ] {
            let frame = result_frame(&SamplingResult {
                model: "test-model".into(),
                text: "square 3".into(),
                stop_reason,
            });
            let obj = frame.as_object().expect("a reply is a JSON object");
            for required in ["role", "content", "model"] {
                assert!(
                    obj.contains_key(required),
                    "the reply must carry `{required}`: {frame}"
                );
            }
            assert_eq!(obj["role"], json!("assistant"), "role is always assistant");
            assert_eq!(obj["content"]["type"], json!("text"));
            assert_eq!(obj["content"]["text"], json!("square 3"));
        }
    }
}
