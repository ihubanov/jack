//! The **sampling host** (#561): the piece that answers an MCP server's `sampling/createMessage`
//! with Jack's own model.
//!
//! `jack-mcp` owns the contract — the [`SamplingHandler`] trait and the wire shapes — but it cannot
//! call a model: adding a `jack-provider` edge there would invert the layering (`jack-mcp` is a
//! consumer of `jack-tools`, nothing more) and risk a cycle. This module is the other half, exactly
//! as `jack-dynmem`'s `JudgeTransport` is implemented by whoever holds the judge: it lives in
//! jack-cli, which owns the session's provider, its budget, and the `--debug` sink, and it is
//! installed **once at startup** through [`jack_mcp::install`] so every transport spawned
//! afterwards answers sampling without the connect path threading a parameter through callers that
//! never ask for one.
//!
//! ## What it decides, in order
//!
//! 1. **A URL-only image is refused** before any model is involved. Jack will not fetch a
//!    third-party host from inside its adapter: that is an egress the operator never approved, and
//!    a server could use it to probe the network on Jack's behalf.
//! 2. **Vision gate** — a request carrying inline image blocks is answered **only** if the
//!    configured model is established to accept images. That is asked of the model itself by
//!    [`RedSquareProbe`], never read from a model-name table (§10.3 rule 1), and the answer is
//!    cached per model and endpoint. `TextOnly` and `Unknown` both **refuse**, naming the cause and
//!    the override knob. An image is never dropped and never silently downgraded to text: a captcha
//!    grid answered blind is a wrong answer the server cannot detect.
//! 3. **Budget** — every answered request is counted against a session cap
//!    ([`SAMPLING_BUDGET_ENV`]). A spent budget refuses rather than silently continuing, because an
//!    MCP server in a retry loop can otherwise bill a model indefinitely.
//! 4. **The call** — one non-streaming provider turn on the session's own adapter and model.
//! 5. **The log** — one `--debug` line per request (counted, model, image count, outcome). The line
//!    carries no prompt text and no image bytes: the debug file is readable by anyone with the
//!    account, and a captcha screenshot is a credential-shaped artifact.
//!
//! ## Model preferences are not honoured
//!
//! A request may carry `modelPreferences` (the server's *hint* about which model it wants). Jack
//! answers on **the operator's configured model**, always: the operator pays for the session, and a
//! server choosing its own model is a cost and a trust decision the operator never made. That
//! choice is recorded in `docs/spec/mcp/sampling.md` §3.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use jack_mcp::{
    vision_override_from_env, vision_support_with, ProbeCache, SamplingContent, SamplingError,
    SamplingHandler, SamplingMessage, SamplingRequest, SamplingResult, SamplingRole, VisionKey,
    VisionProbe, VisionSupport, RED_SQUARE_ANSWER, RED_SQUARE_PNG_B64, RED_SQUARE_QUESTION,
};
// #561: `Stream` is in scope only so `poll_next` can be called on the provider's `EventStream`.
// No executor is involved: both shipped decoders answer `Poll::Ready` from an already-open reader,
// and `block_on` is forbidden here (nesting a runtime inside the MCP transport's own would panic).
use futures_core::Stream;
use jack_provider::{ContentBlock, Message, Origin, Provider, Request, Role, StopReason};

/// The session cap on answered sampling requests (`JACK_SAMPLING_BUDGET`).
///
/// The issue requires every sampling request to be **budgeted**, and this is the budget: a count,
/// because a sampling answer's token cost is `max_tokens`-bounded and a count is what an operator
/// can reason about. Read once per handler construction; an unreadable or zero value falls back to
/// [`DEFAULT_SAMPLING_BUDGET`] rather than disabling the cap, because "the limit did not parse"
/// must never mean "no limit".
pub const SAMPLING_BUDGET_ENV: &str = "JACK_SAMPLING_BUDGET";

/// The default session cap on answered sampling requests.
///
/// Chosen for the motivating case: a captcha solver asks per grid, a few dozen grids per page in
/// the worst case, and a session that needs thousands is a server in a loop, not a session. An
/// operator who needs more sets the env knob.
pub const DEFAULT_SAMPLING_BUDGET: u64 = 200;

/// The output-token cap for a sampling answer, when the server did not send `maxTokens`.
///
/// A sampling answer is a sentence or two ("square 3", "the bus is at row 2 column 1"), so a large
/// cap only buys the chance of a runaway bill.
const DEFAULT_SAMPLING_TOKENS: u32 = 256;

/// The largest `maxTokens` a sampling request may ask for.
///
/// A server must not be able to talk the client into a 32k-token generation on the operator's
/// account, so its `maxTokens` is honoured only up to this ceiling.
const MAX_SAMPLING_TOKENS: u32 = 4_096;

/// The real [`SamplingHandler`]: answers on the session's provider, model, and budget.
pub struct ProviderSamplingHandler {
    provider: Arc<dyn Provider>,
    /// The model that answers, resolved the same way the turn resolves it.
    model: String,
    /// How many answers this session has already given.
    answered: AtomicU64,
    /// The most it may give.
    budget: u64,
    /// Per-model, per-endpoint vision answers, asked once (§11.7 rule 3).
    vision: ProbeCache,
    /// The endpoint the model is reached at, part of the vision cache key.
    endpoint: String,
}

impl ProviderSamplingHandler {
    /// Build the handler the session installs.
    ///
    /// `provider` and `model` come from the same resolution the turn itself uses, so a sampling
    /// answer is produced by exactly the adapter and model the operator configured — never a second
    /// selection that could drift from the session's.
    #[must_use]
    pub fn new(provider: Arc<dyn Provider>, model: String) -> Self {
        Self {
            provider,
            model,
            answered: AtomicU64::new(0),
            budget: budget_from_env(),
            vision: ProbeCache::new(),
            endpoint: vision_endpoint(),
        }
    }

    /// How many answers have been given this session.
    ///
    /// Test-only. The fmt-clippy job's last step lints jack-cli with `--features tui` and WITHOUT
    /// `--all-targets` on purpose (.gitlab-ci.yml, #497), so a `#[cfg(test)]` caller does not count
    /// and `-D dead-code` rejects an ungated accessor. Reading the counter is genuinely test-only,
    /// so it is gated here rather than kept as an unused production accessor.
    #[cfg(test)]
    #[must_use]
    pub fn answered(&self) -> u64 {
        self.answered.load(Ordering::SeqCst)
    }

    /// Override the budget. Test-only seam; the production value always comes from the env knob.
    #[cfg(test)]
    fn with_budget(mut self, budget: u64) -> Self {
        self.budget = budget;
        self
    }
}

/// Resolve the budget from [`SAMPLING_BUDGET_ENV`], falling back to the default.
///
/// An unreadable value ("abc", "-3") and an explicit `0` both fall back to
/// [`DEFAULT_SAMPLING_BUDGET`]: a zero cap would silently disable sampling for a session whose
/// operator probably meant "unlimited", and unlimited is the one thing this budget exists to
/// prevent. The fallback is deliberate and is stated in the spec.
fn budget_from_env() -> u64 {
    std::env::var(SAMPLING_BUDGET_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(DEFAULT_SAMPLING_BUDGET)
}

/// The first image block that carries **only** a URL, if any.
///
/// Those are refused rather than fetched (see [`ProviderSamplingHandler::sample`]).
fn url_only_image(request: &SamplingRequest) -> Option<&str> {
    request.messages.iter().find_map(|message| {
        message.content.iter().find_map(|block| match block {
            SamplingContent::Image {
                data: None,
                url: Some(url),
                ..
            } => Some(url.as_str()),
            _ => None,
        })
    })
}

impl SamplingHandler for ProviderSamplingHandler {
    fn sample(&self, request: SamplingRequest) -> Result<SamplingResult, SamplingError> {
        // 0. A URL-only image is refused before any model is involved: Jack does not fetch a
        //    third-party host from inside its adapter.
        if let Some(url) = url_only_image(&request) {
            let why = format!(
                "an image block references `{url}` by URL; this client only accepts inline \
                 (base64 `data`) images, because fetching an arbitrary host would be net egress \
                 the operator never approved"
            );
            jack_provider::debug::log(&format!("sampling: refused — url-only image `{url}`"));
            return Err(SamplingError::Refused(why));
        }
        // 1. The vision gate. It runs BEFORE the budget is charged: a request this client will
        //    never answer must not consume the session's allowance. The answer comes from the
        //    probe, never a model-name table (§10.3 rule 1), and is cached per model+endpoint.
        if request.images > 0 {
            let key = VisionKey::new(&self.model, &self.endpoint);
            let probe = RedSquareProbe::new(Arc::clone(&self.provider), self.endpoint.clone());
            let cached = CachedProbe {
                cache: &self.vision,
                inner: &probe,
            };
            let support = vision_support_with(
                &self.model,
                vision_override_from_env().as_deref(),
                &key,
                &cached,
            );
            if let Some(why) = support.refusal() {
                jack_provider::debug::log(&format!(
                    "sampling: refused — {} image block(s) for model `{}`",
                    request.images, self.model
                ));
                return Err(SamplingError::Refused(why));
            }
        }
        // 2. The budget. Charged for every answer actually attempted, so a server that then fails
        //    on the wire still spends its allowance — the request did reach the model.
        let spent = self.answered.fetch_add(1, Ordering::SeqCst);
        if spent >= self.budget {
            let why = format!(
                "this session's sampling budget is spent ({0}/{0} answered); set {SAMPLING_BUDGET_ENV} \
                 to allow more",
                self.budget
            );
            jack_provider::debug::log(&format!(
                "sampling: refused — budget spent ({}/{}) model=`{}`",
                self.budget, self.budget, self.model
            ));
            return Err(SamplingError::Refused(why));
        }
        // 3-4. Build on the session's adapter and run one non-streaming turn.
        let answer = self.run(build_request(&self.model, &request));
        // 5. One debug line per request, whether it answered or failed.
        match &answer {
            Ok(result) => jack_provider::debug::log(&format!(
                "sampling: answered #{} images={} model={} stop={} chars={}",
                spent + 1,
                request.images,
                result.model,
                result.stop_reason.as_deref().unwrap_or("none"),
                result.text.chars().count()
            )),
            Err(err) => jack_provider::debug::log(&format!(
                "sampling: failed #{} images={} model={} error={err}",
                spent + 1,
                request.images,
                self.model
            )),
        }
        answer
    }
}

impl ProviderSamplingHandler {
    /// Run the request and assemble the answer.
    ///
    /// Both wire decoders are synchronous (they answer `Poll::Ready` from an already-open reader),
    /// so the stream is driven with a no-op waker and no async runtime. That is deliberate: the
    /// transport that will carry this answer back owns its own runtime by design (#392), and
    /// nesting a second `block_on` inside it would panic.
    fn run(&self, request: Request) -> Result<SamplingResult, SamplingError> {
        let mut stream = self
            .provider
            .stream(request)
            .map_err(|e| SamplingError::Failed(e.to_string()))?;
        let mut assembler = jack_provider::TurnAssembler::new();
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        loop {
            match std::pin::Pin::new(&mut stream).poll_next(&mut cx) {
                std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
                std::task::Poll::Ready(Some(Err(err))) => {
                    return Err(SamplingError::Failed(err.to_string()))
                }
                std::task::Poll::Ready(None) => break,
                // The shipped decoders never return `Pending`; stop rather than spin if one ever
                // does, and let the empty-text check below name the failure.
                std::task::Poll::Pending => break,
            }
        }
        let turn = assembler.finish();
        let text: String = turn
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        if text.trim().is_empty() {
            // A sampling answer with no text is useless to the server, and `createMessage` has no
            // way to say "the model said nothing" — say it as a failure instead of an empty string
            // the server would treat as an answer.
            return Err(SamplingError::Failed(format!(
                "the model returned no text (stop reason: {})",
                turn.stop_reason
                    .map_or_else(|| "none".to_string(), |reason| format!("{reason:?}"))
            )));
        }
        Ok(SamplingResult {
            model: turn.model.unwrap_or_else(|| self.model.clone()),
            text,
            stop_reason: turn.stop_reason.map(stop_reason_str),
        })
    }
}

/// The probe that asks the session's own provider whether it can see images (#555, §11.7).
///
/// It sends [`RED_SQUARE_PNG_B64`] — an 8×8 solid red square — with [`RED_SQUARE_QUESTION`] and
/// reads back one word. A **no-image control** runs first-ish alongside it: the same question with
/// no image attached must NOT answer [`RED_SQUARE_ANSWER`], otherwise the model is guessing from
/// the question text alone and its "red" on the real probe proves nothing.
///
/// Every failure path answers [`VisionSupport::Unknown`], never `Images`: a probe that could not
/// run is not evidence of vision (§11.7 rule 2).
pub struct RedSquareProbe {
    provider: Arc<dyn Provider>,
    /// The endpoint the model is reached at, so the cache key separates two deployments of one
    /// model name (§11.7 rule 1).
    endpoint: String,
}

impl RedSquareProbe {
    /// Build a probe over the session's provider.
    #[must_use]
    pub fn new(provider: Arc<dyn Provider>, endpoint: impl Into<String>) -> Self {
        Self {
            provider,
            endpoint: endpoint.into(),
        }
    }

    /// Run one model call carrying exactly one user message, returning its text.
    fn ask(&self, model: &str, blocks: Vec<ContentBlock>) -> Result<String, String> {
        let request = Request {
            model: model.to_string(),
            system: None,
            messages: vec![Message {
                role: Role::User,
                content: blocks,
                is_meta: false,
                // #962: one message IS this sub-run's whole ask, so it is all the operator there is.
                origin: Origin::Operator,
            }],
            tools: Vec::new(),
            // One word is the whole answer — but a reasoning model fills its scratchpad FIRST.
            // On the operator's gateway content is null at 64 tokens and "Red" at 512, so a
            // budget of 8 can never observe an answer and the probe always answered Unknown.
            max_tokens: 512,
            // The wire adapters decode SSE only, so a non-streaming request yields zero frames
            // and reads as "the stream ended before a stop reason". Ask for the stream, exactly
            // as the turn path does.
            stream: true,
            effort: None,
            logprobs: false,
            top_logprobs: None,
            output_format: None,
        };
        let mut stream = self.provider.stream(request).map_err(|e| e.to_string())?;
        let mut assembler = jack_provider::TurnAssembler::new();
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        loop {
            match std::pin::Pin::new(&mut stream).poll_next(&mut cx) {
                std::task::Poll::Ready(Some(Ok(event))) => assembler.push(&event),
                std::task::Poll::Ready(Some(Err(err))) => return Err(err.to_string()),
                std::task::Poll::Ready(None) | std::task::Poll::Pending => break,
            }
        }
        Ok(assembler
            .finish()
            .blocks
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>())
    }
}

impl VisionProbe for RedSquareProbe {
    fn probe(&self, key: &VisionKey) -> VisionSupport {
        let model = key.model.trim();
        if model.is_empty() {
            return VisionSupport::Unknown("no model is configured".to_string());
        }
        // 1. The control: the question WITHOUT an image. A model that answers "red" here is reading
        //    the question, not the picture, so its answer to the real probe carries no information.
        let control = self.ask(
            model,
            vec![ContentBlock::Text {
                text: RED_SQUARE_QUESTION.to_string(),
            }],
        );
        if let Err(why) = &control {
            // Without a control the real probe cannot be interpreted: "red" would not be
            // attributable to the image. Establish nothing rather than guess.
            return VisionSupport::Unknown(format!(
                "the vision probe's no-image control could not be run against `{}` at `{}`: {why}",
                key.model, self.endpoint
            ));
        }
        // The `Err` case returned above, so reaching here means the control produced a reply.
        let control_says_red = control.as_ref().is_ok_and(|text| says_red(text));
        if control_says_red {
            return VisionSupport::Unknown(format!(
                "the model answered `{RED_SQUARE_ANSWER}` with no image attached, so its answer \
                 to the image probe cannot establish that it sees images"
            ));
        }
        // 2. The real probe: the red square plus the same question.
        let probe = self.ask(
            model,
            vec![
                ContentBlock::Image {
                    data: RED_SQUARE_PNG_B64.to_string(),
                    media_type: "image/png".to_string(),
                },
                ContentBlock::Text {
                    text: RED_SQUARE_QUESTION.to_string(),
                },
            ],
        );
        match probe {
            Ok(text) if says_red(&text) => VisionSupport::Images,
            // An EMPTY reply is not evidence the model is blind: it may have refused, or been
            // truncated, or answered in a shape this decoder does not read. Treating that as
            // "text-only" would silently disable images for a model that can see them — the same
            // class of error as assuming vision it does not have.
            Ok(text) if text.trim().is_empty() => VisionSupport::Unknown(format!(
                "the vision probe got an empty reply from `{}` at `{}`, which establishes nothing",
                key.model, self.endpoint
            )),
            // It answered the question, just not with red, while answering the no-image control
            // sensibly. That is a model reading text and not the picture.
            Ok(_) => VisionSupport::TextOnly,
            // The call itself failed. That is NOT evidence of anything — least of all vision.
            Err(why) => VisionSupport::Unknown(format!(
                "the vision probe could not be run against `{}` at `{}`: {why}",
                key.model, self.endpoint
            )),
        }
    }
}

/// Whether a model's reply names red, tolerant of casing and surrounding punctuation.
///
/// Deliberately narrow: a reply that does not contain the word "red" is not evidence of vision, and
/// a reply containing it is only taken as evidence when the no-image control did *not* also say it.
fn says_red(text: &str) -> bool {
    text.to_ascii_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| word == RED_SQUARE_ANSWER)
}

/// A [`VisionProbe`] that consults a [`ProbeCache`] before asking anything.
///
/// The cache is the thing that makes §11.7 rule 3 true: one answer per (model, endpoint) for the
/// life of the process, so a fan-out of image-bearing requests asks the model once, not per
/// request.
struct CachedProbe<'a> {
    cache: &'a ProbeCache,
    inner: &'a RedSquareProbe,
}

impl VisionProbe for CachedProbe<'_> {
    fn probe(&self, key: &VisionKey) -> VisionSupport {
        self.cache.resolve(key, self.inner)
    }
}

/// The endpoint the configured model is reached at, for the vision cache key.
///
/// Best-effort on purpose: an unknown endpoint is `""`, which is a cache entry of its own rather
/// than a wildcard, so an unconfigured endpoint never reuses another endpoint's answer. Read from
/// the environment because `jack-mcp` has no provider and this is the only place that knows both.
fn vision_endpoint() -> String {
    first_set(&["JACK_BASE_URL", "JACK_ENDPOINT", "HUNCH_BACKEND_URL"]).unwrap_or_default()
}

/// The first non-empty value among `keys`.
fn first_set(keys: &[&str]) -> Option<String> {
    keys.iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|v| !v.trim().is_empty())
}

/// Project the parsed request onto one provider [`Request`].
fn build_request(model: &str, request: &SamplingRequest) -> Request {
    Request {
        model: model.to_string(),
        system: request.system_prompt.clone(),
        messages: request
            .messages
            .iter()
            .map(message_to_provider)
            .collect::<Vec<_>>(),
        // A sampling answer is plain text. Offering tools would let a server drive Jack's tool set
        // through a sampling request — a privilege the MCP contract does not grant and this client
        // does not volunteer.
        tools: Vec::new(),
        max_tokens: request
            .max_tokens
            .unwrap_or(DEFAULT_SAMPLING_TOKENS)
            .clamp(1, MAX_SAMPLING_TOKENS),
        // Both wire adapters decode SSE ONLY: a non-streaming request yields zero frames, the
        // stream reports EOS immediately, and the call reads as "the model returned no text".
        // Sampling must therefore ask for the stream, exactly as the turn path does (#561).
        stream: true,
        effort: None,
        logprobs: false,
        top_logprobs: None,
        output_format: None,
    }
}

/// One parsed sampling message → one provider [`Message`].
///
/// A text block becomes [`ContentBlock::Text`]; an inline image becomes [`ContentBlock::Image`],
/// which the wire adapters project onto their own image shape. A URL-only image never reaches here
/// (`sample` refuses it first); the `None` arm is the belt to that braces.
fn message_to_provider(message: &SamplingMessage) -> Message {
    let role = match message.role {
        SamplingRole::User => Role::User,
        SamplingRole::Assistant => Role::Assistant,
    };
    let content = message
        .content
        .iter()
        .filter_map(|block| match block {
            SamplingContent::Text(text) => Some(ContentBlock::Text { text: text.clone() }),
            SamplingContent::Image {
                data: Some(data),
                media_type,
                ..
            } => Some(ContentBlock::Image {
                data: data.clone(),
                media_type: media_type
                    .clone()
                    .unwrap_or_else(|| "image/png".to_string()),
            }),
            SamplingContent::Image { data: None, .. } => None,
        })
        .collect();
    Message {
        role,
        content,
        is_meta: false,
        // #962: a row of the conversation handed down to the host run — the ask for that run.
        origin: Origin::Operator,
    }
}

/// Map the provider's stop reason onto the MCP `stopReason` spelling.
fn stop_reason_str(reason: StopReason) -> String {
    match reason {
        StopReason::EndTurn => "endTurn",
        StopReason::MaxTokens => "maxTokens",
        StopReason::StopSequence => "stopSequence",
        StopReason::ToolUse => "toolUse",
        StopReason::Other(_) => "endTurn",
    }
    .to_string()
}

/// Install the process-wide sampling handler for this session (#561).
///
/// Called once from the entry path that has both the provider and the resolved model. **Never
/// fatal**: a second call is a no-op (the first installation wins for the process) and an empty
/// model id leaves the seam uninstalled, so a sampling request is refused by name — "no handler" —
/// rather than by a provider call that would fail for a missing model.
pub fn install(provider: Arc<dyn Provider>, model: String) {
    if model.trim().is_empty() {
        return;
    }
    let handler = Arc::new(ProviderSamplingHandler::new(provider, model));
    jack_mcp::install(handler);
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::{Event, ProviderError, Quirks};
    use std::sync::Mutex;

    /// A provider that answers every call with the same frames and records the requests it saw.
    struct StubProvider {
        /// Frames are rebuilt for every call. `ProviderError` is not `Clone` (`Event` is), so the
        /// frame list cannot simply be cloned — and a provider is asked for a fresh stream per
        /// call anyway. A stub that instead DRAINED its frames in `stream` answered the SECOND call
        /// on one handler with an empty stream, which surfaced as "the model returned no text": it
        /// read like a product bug but was the fixture giving up. It stayed hidden until the lint
        /// stage stopped short-circuiting `feature-live-transport`.
        frames: Box<dyn Fn() -> Vec<Result<Event, ProviderError>> + Send + Sync>,
        seen: Mutex<Vec<Request>>,
    }

    impl StubProvider {
        fn answering(text: &str) -> Self {
            let text = text.to_string();
            Self {
                frames: Box::new(move || {
                    vec![
                        Ok(Event::MessageStart {
                            id: "m1".into(),
                            role: Role::Assistant,
                            model: Some("stub-model".into()),
                        }),
                        Ok(Event::TextDelta { text: text.clone() }),
                        Ok(Event::MessageStop {
                            stop_reason: StopReason::EndTurn,
                        }),
                    ]
                }),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn failing() -> Self {
            Self {
                frames: Box::new(|| vec![Err(ProviderError::Protocol("boom".into()))]),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn silent() -> Self {
            Self {
                frames: Box::new(|| {
                    vec![Ok(Event::MessageStop {
                        stop_reason: StopReason::MaxTokens,
                    })]
                }),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> usize {
            self.seen.lock().unwrap().len()
        }

        fn last(&self) -> Request {
            self.seen
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("a request")
        }
    }

    impl Provider for StubProvider {
        fn name(&self) -> &str {
            "stub"
        }
        fn quirks(&self) -> Quirks {
            Quirks::VANILLA
        }
        fn stream(&self, request: Request) -> Result<jack_provider::EventStream, ProviderError> {
            self.seen.lock().unwrap().push(request);
            // Fresh frames per call: a real provider answers every call, and the budget and
            // max_tokens tests sample twice through one handler.
            let frames = (self.frames)();
            Ok(Box::pin(FixedStream(frames.into())))
        }
    }

    /// A minimal [`futures_core::Stream`] over a fixed frame list. The providers' real decoders
    /// behave the same way: every poll is `Ready`.
    struct FixedStream(std::collections::VecDeque<Result<Event, ProviderError>>);

    impl futures_core::Stream for FixedStream {
        type Item = Result<Event, ProviderError>;
        fn poll_next(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Option<Self::Item>> {
            std::task::Poll::Ready(self.0.pop_front())
        }
    }

    fn request_with_images(images: usize) -> SamplingRequest {
        let mut content = vec![SamplingContent::Text("which square?".into())];
        for _ in 0..images {
            content.push(SamplingContent::Image {
                data: Some("iVBORw0KGgo=".into()),
                media_type: Some("image/png".into()),
                url: None,
            });
        }
        SamplingRequest {
            messages: vec![SamplingMessage {
                role: SamplingRole::User,
                content,
            }],
            system_prompt: None,
            max_tokens: None,
            images,
        }
    }

    #[test]
    fn a_text_request_is_answered_on_the_session_model() {
        let provider = Arc::new(StubProvider::answering("square 3"));
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        let result = handler.sample(request_with_images(0)).unwrap();
        assert_eq!(result.text, "square 3");
        // The provider reported its own effective model id; it is echoed, not the requested one.
        assert_eq!(result.model, "stub-model");
        assert_eq!(result.stop_reason.as_deref(), Some("endTurn"));
        let sent = provider.last();
        // No tools are advertised to a sampling answer: a server must not drive Jack's tool set.
        assert!(sent.tools.is_empty());
        // The answer is STREAMED: both wire adapters decode SSE only, so a non-streaming request
        // yields zero frames and reads as "no text" (#561).
        assert!(sent.stream);
        assert_eq!(sent.model, "test-model");
    }

    /// A transport that answers the way a real gateway does: SSE when the request asks to stream,
    /// one JSON object when it does not — and it records every encoded request.
    ///
    /// The difference is the point. A transport that replayed SSE regardless of what was asked
    /// would let `stream: false` pass the test below, so it could not catch the regression that
    /// test exists to catch.
    #[derive(Clone)]
    struct RecordingTransport {
        seen: Arc<Mutex<Vec<jack_provider::WireRequest>>>,
    }

    impl jack_provider::Transport for RecordingTransport {
        fn send(
            &self,
            request: &jack_provider::WireRequest,
        ) -> Result<Box<dyn std::io::BufRead + Send>, ProviderError> {
            self.seen.lock().unwrap().push(request.clone());
            let streaming = serde_json::from_str::<serde_json::Value>(&request.body)
                .ok()
                .and_then(|body| body.get("stream").and_then(serde_json::Value::as_bool))
                .unwrap_or(false);
            let body: &[u8] = if streaming {
                // A captured Messages-wire transcript, the shape the fixtures under
                // `conformance/fixtures/provider/` carry.
                b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"m1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[],\"model\":\"stub-model\",\"stop_reason\":null}}\n\nevent: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\"index\":0}\n\nevent: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"},\"index\":0}\n\nevent: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\nevent: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":1}}\n\nevent: message_stop\ndata: {\"type\":\"message_stop\"}\n\n"
            } else {
                // What a gateway actually returns for a non-streamed request: one JSON object,
                // with no `data:` lines, so the SSE decoder yields zero frames.
                br#"{"id":"m1","type":"message","role":"assistant","content":[{"type":"text","text":"ok"}],"model":"stub-model","stop_reason":"end_turn"}"#
            };
            Ok(Box::new(std::io::Cursor::new(body.to_vec())))
        }
    }

    #[test]
    fn a_sampling_call_answers_through_the_real_wire_adapter() {
        // #561 regression, at the level it actually broke. Both shipped adapters decode SSE ONLY,
        // so a request that does not ask to stream comes back as zero frames and the call fails as
        // "the model returned no text" — which is exactly how live sampling failed on the fleet host.
        // This drives the REAL wire adapter over a transport that answers like a gateway, so
        // asking for a non-streamed body fails here the same way it failed in the field.
        let transport = RecordingTransport {
            seen: Arc::new(Mutex::new(Vec::new())),
        };
        let provider = Arc::new(jack_provider::AnthropicWire::with_transport(
            // Never dialed: the transport replays a body. Not on the egress denylist, so the
            // guard's fetch-otherwise branch is the one exercised.
            "http://127.0.0.1:1",
            Box::new(transport.clone()),
        ));
        let handler = ProviderSamplingHandler::new(provider, "stub-model".into());
        let result = handler
            .sample(request_with_images(0))
            .expect("a sampling call must answer through the shipped adapter");
        assert_eq!(result.text, "ok");
        // The request that went out must ask to stream. Asserting this makes the test fail if the
        // flag is flipped back, rather than depending on the transport's tolerance.
        let sent = transport
            .seen
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("one encoded request");
        let body: serde_json::Value =
            serde_json::from_str(&sent.body).expect("the wire body is JSON");
        assert_eq!(
            body.get("stream").and_then(serde_json::Value::as_bool),
            Some(true),
            "a sampling request must stream: both wire adapters decode SSE only, and a \
             non-streamed body decodes to zero frames (#561)"
        );
    }

    /// A provider that answers the red-square probe the way a given model would, and answers any
    /// other request with `answer`.
    ///
    /// It is keyed on the probe's own QUESTION, so the test can tell the capability question apart
    /// from the sampling request whose gate it feeds.
    struct VisionStub {
        /// Whether this model can actually see the image.
        sees_red: bool,
        /// The text returned for a normal sampling request.
        answer: String,
        seen: Mutex<Vec<Request>>,
    }

    impl VisionStub {
        fn new(sees_red: bool, answer: &str) -> Self {
            Self {
                sees_red,
                answer: answer.to_string(),
                seen: Mutex::new(Vec::new()),
            }
        }

        fn requests(&self) -> usize {
            self.seen.lock().unwrap().len()
        }

        fn last(&self) -> Request {
            self.seen
                .lock()
                .unwrap()
                .last()
                .cloned()
                .expect("a request")
        }
    }

    impl Provider for VisionStub {
        fn name(&self) -> &str {
            "vision-stub"
        }
        fn quirks(&self) -> Quirks {
            Quirks::VANILLA
        }
        fn stream(&self, request: Request) -> Result<jack_provider::EventStream, ProviderError> {
            let has_image = request
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .any(|b| matches!(b, ContentBlock::Image { .. }));
            // The probe is identified by its OWN QUESTION, not by a token budget. It asks for 512
            // tokens now (a reasoning model fills its scratchpad before emitting content), which
            // is no longer distinguishable from a sampling answer's default of 256.
            let is_probe = request
                .messages
                .iter()
                .flat_map(|m| &m.content)
                .any(|b| matches!(b, ContentBlock::Text { text } if text.as_str() == RED_SQUARE_QUESTION));
            let text = if is_probe {
                if has_image && self.sees_red {
                    "red".to_string()
                } else {
                    // The no-image control, and a blind model's look at the image, both say this.
                    "purple".to_string()
                }
            } else {
                self.answer.clone()
            };
            self.seen.lock().unwrap().push(request);
            Ok(Box::pin(FixedStream(
                vec![
                    Ok(Event::MessageStart {
                        id: "m1".into(),
                        role: Role::Assistant,
                        model: Some("stub-model".into()),
                    }),
                    Ok(Event::TextDelta { text }),
                    Ok(Event::MessageStop {
                        stop_reason: StopReason::EndTurn,
                    }),
                ]
                .into(),
            )))
        }
    }

    /// A provider whose every call fails, so the probe cannot be run at all.
    struct BrokenProvider;

    impl Provider for BrokenProvider {
        fn name(&self) -> &str {
            "broken"
        }
        fn quirks(&self) -> Quirks {
            Quirks::VANILLA
        }
        fn stream(&self, _request: Request) -> Result<jack_provider::EventStream, ProviderError> {
            Err(ProviderError::Protocol("boom".into()))
        }
    }

    #[test]
    fn an_image_request_is_refused_when_the_probe_finds_the_model_text_only() {
        // The probe answers "purple" to the image: this model does not see it. The answer comes
        // from asking the model, not from its name — there is no name table any more.
        let provider = Arc::new(VisionStub::new(false, "never reached"));
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        let err = handler.sample(request_with_images(1)).unwrap_err();
        assert!(matches!(err, SamplingError::Refused(_)), "got {err:?}");
        assert!(format!("{err:?}").contains("text-only"), "{err:?}");
        // The control and the probe ran; the sampling request itself never did, and the vision
        // question did not charge the sampling budget.
        assert_eq!(
            provider.requests(),
            2,
            "control + probe, and no answer attempt"
        );
        assert_eq!(handler.answered(), 0);
    }

    #[test]
    fn an_unanswerable_probe_refuses_an_image_request_by_name() {
        // §11.7 rule 2: a probe that cannot run is NOT read as "yes".
        let provider = Arc::new(BrokenProvider);
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        let err = handler.sample(request_with_images(1)).unwrap_err();
        let message = format!("{err:?}");
        assert!(message.contains("not established"), "{message}");
        assert!(message.contains("JACK_SAMPLING_VISION"), "{message}");
        assert!(matches!(err, SamplingError::Refused(_)), "got {err:?}");
    }

    #[test]
    fn an_image_request_passes_when_the_probe_establishes_vision() {
        let provider = Arc::new(VisionStub::new(true, "row 2 column 1"));
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        let result = handler.sample(request_with_images(1)).unwrap();
        assert_eq!(result.text, "row 2 column 1");
        // The image reached the model as a real block, not text and not a drop.
        let images = provider.last().messages[0]
            .content
            .iter()
            .filter(|b| matches!(b, ContentBlock::Image { .. }))
            .count();
        assert_eq!(images, 1);
    }

    #[test]
    fn the_vision_probe_is_asked_once_across_many_image_requests() {
        // §11.7 rule 3: one decision per session, not one per request.
        let provider = Arc::new(VisionStub::new(true, "ok"));
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        handler.sample(request_with_images(1)).expect("first");
        handler.sample(request_with_images(1)).expect("second");
        // control + probe once, plus one real answer per request.
        assert_eq!(provider.requests(), 4, "the probe must not be re-asked");
    }

    #[test]
    fn a_url_only_image_is_refused_rather_than_fetched() {
        let provider = Arc::new(StubProvider::answering("never reached"));
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        let request = SamplingRequest {
            messages: vec![SamplingMessage {
                role: SamplingRole::User,
                content: vec![SamplingContent::Image {
                    data: None,
                    media_type: None,
                    url: Some("https://example.invalid/x.png".into()),
                }],
            }],
            system_prompt: None,
            max_tokens: None,
            images: 1,
        };
        let err = handler.sample(request).unwrap_err();
        assert!(matches!(err, SamplingError::Refused(_)), "got {err:?}");
        assert!(format!("{err:?}").contains("inline"), "{err:?}");
        assert_eq!(provider.requests(), 0);
    }

    #[test]
    fn max_tokens_is_clamped_so_a_server_cannot_set_the_bill() {
        let provider = Arc::new(StubProvider::answering("ok"));
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        let mut request = request_with_images(0);
        request.max_tokens = Some(1_000_000);
        handler.sample(request).unwrap();
        assert_eq!(provider.last().max_tokens, MAX_SAMPLING_TOKENS);
        // A server asking for nothing in particular gets the small default.
        provider.last();
        let mut request = request_with_images(0);
        request.max_tokens = None;
        handler.sample(request).unwrap();
        assert_eq!(provider.last().max_tokens, DEFAULT_SAMPLING_TOKENS);
    }

    #[test]
    fn the_budget_refuses_once_it_is_spent() {
        let provider = Arc::new(StubProvider::answering("ok"));
        let handler =
            ProviderSamplingHandler::new(provider.clone(), "test-model".into()).with_budget(2);
        assert!(handler.sample(request_with_images(0)).is_ok());
        assert!(handler.sample(request_with_images(0)).is_ok());
        let err = handler.sample(request_with_images(0)).unwrap_err();
        assert!(matches!(err, SamplingError::Refused(_)), "got {err:?}");
        assert!(format!("{err:?}").contains("budget"), "{err:?}");
        // Two answers reached the model; the third never did.
        assert_eq!(provider.requests(), 2);
    }

    #[test]
    fn a_failed_call_is_a_failure_not_an_empty_answer() {
        let provider = Arc::new(StubProvider::failing());
        let handler = ProviderSamplingHandler::new(provider, "test-model".into());
        let err = handler.sample(request_with_images(0)).unwrap_err();
        assert!(matches!(err, SamplingError::Failed(_)), "got {err:?}");
        assert!(format!("{err:?}").contains("boom"), "{err:?}");
    }

    #[test]
    fn a_turn_with_no_text_is_a_failure_naming_the_stop_reason() {
        let provider = Arc::new(StubProvider::silent());
        let handler = ProviderSamplingHandler::new(provider, "test-model".into());
        let err = handler.sample(request_with_images(0)).unwrap_err();
        let message = format!("{err:?}");
        assert!(message.contains("no text"), "{message}");
        assert!(message.contains("MaxTokens"), "{message}");
    }

    #[test]
    fn the_budget_falls_back_to_the_default_when_unreadable() {
        // "abc" and "0" are the two ways a knob is meant but not spelled; both must cap, not disable.
        assert_eq!(budget_from_env_for(Some("abc")), DEFAULT_SAMPLING_BUDGET);
        assert_eq!(budget_from_env_for(Some("0")), DEFAULT_SAMPLING_BUDGET);
        assert_eq!(budget_from_env_for(Some("  ")), DEFAULT_SAMPLING_BUDGET);
        assert_eq!(budget_from_env_for(Some("7")), 7);
        assert_eq!(budget_from_env_for(None), DEFAULT_SAMPLING_BUDGET);
    }

    /// The pure heart of [`budget_from_env`], so the test need not touch the process environment
    /// (which is shared with every other test in this binary).
    fn budget_from_env_for(raw: Option<&str>) -> u64 {
        raw.and_then(|raw| raw.trim().parse::<u64>().ok())
            .filter(|n| *n > 0)
            .unwrap_or(DEFAULT_SAMPLING_BUDGET)
    }

    #[test]
    fn the_stop_reason_spellings_match_the_mcp_contract() {
        assert_eq!(stop_reason_str(StopReason::EndTurn), "endTurn");
        assert_eq!(stop_reason_str(StopReason::MaxTokens), "maxTokens");
        assert_eq!(stop_reason_str(StopReason::StopSequence), "stopSequence");
        assert_eq!(stop_reason_str(StopReason::ToolUse), "toolUse");
        assert_eq!(stop_reason_str(StopReason::Other("x".into())), "endTurn");
    }

    #[test]
    fn the_request_keeps_the_servers_system_prompt() {
        let provider = Arc::new(StubProvider::answering("ok"));
        let handler = ProviderSamplingHandler::new(provider.clone(), "test-model".into());
        let mut request = request_with_images(0);
        request.system_prompt = Some("You solve captchas.".into());
        handler.sample(request).unwrap();
        assert_eq!(
            provider.last().system.as_deref(),
            Some("You solve captchas.")
        );
    }
}
