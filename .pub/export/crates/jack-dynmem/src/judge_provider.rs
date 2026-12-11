//! #562 piece B — **which Hunch mode runs, decided from which provider Jack talks to**.
//!
//! Hunch's dynamic-memory judge has four modes, and which one is *available* is a property of the
//! provider behind `JACK_BASE_URL`, not of Jack:
//!
//! * `one_token` — the best. Needs logprobs on the **first** token with thinking off.
//! * `deliberate` — self-hosted only (it needs an unconstrained reasoning pass).
//! * `sample` — the no-logprobs path: 7 votes, 7–50× the cost, coarse probabilities.
//! * `auto` — Hunch's own fallback.
//!
//! Bundled Hunch is v2.1.0, so this module **decides** and **shapes**; it never guesses. The
//! decision is a pure function of the provider class and a [`ProviderProbe`] — the measured facts
//! (logprobs? does the constraint bind? does the model only think?) — so the whole table is
//! unit-testable with no network and no model.
//!
//! ## The decision table (authoritative: hunch-dev, issue #562)
//!
//! | row | facts | decision |
//! |-----|-------|----------|
//! | (a) | constraint honoured **and** logprobs | `one_token`, `constrained=true` |
//! | (b) | thinks-only | `deliberate`, self-hosted only |
//! | (c) | constraint ignored **but** logprobs | `one_token`, `constrained=false` |
//! | (d) | no logprobs | `sample` |
//! | (e) | sample not available / sample failed | Hunch OFF — **clean and VISIBLE**, never silent |
//!
//! Row (c) is the OpenRouter open-model case, proven there by measurement: Gemma-4-31B 98.8% and
//! Qwen3.5-397B 99.6% accuracy with `constrained=false`. Row (e) is the only row that disables the
//! judge, so it carries a human-readable reason which the transport emits through its `[hunch]`
//! debug sink (see [`OffReason`]) and records as the spawn cause — the off path can never be a
//! silent no-verdict.
//!
//! ## The flag, and why the default is OFF
//!
//! Everything here is behind `JACK_JUDGE_PROVIDER_AUTO` ([`jack_config::JUDGE_PROVIDER_AUTO_KEYS`]),
//! **default OFF**: absent/blank/falsy keeps [`crate::judge_child::LibraryTransport::spawn`]
//! byte-identical — the same command, the same environment vector, the same managed config. Only
//! an explicit truthy value (`1`/`true`/`yes`/`on`) turns the selection on. Per the standing rule
//! (issue #562 acceptance), a Hunch integration stays behind a flag until it wins an A/B.
//!
//! ## The probe seam
//!
//! The probe cache — one probe per `(backend_url, model, hunch_version)`, re-probed on `off_label`,
//! on repeated missing logprobs, or on a 400 that names a field — is owned by a **parallel**
//! worker. [`ProviderProbe`] is the seam between them: this module reads facts, that module
//! measures them, and neither edits the other's file.
//!
//! ## Provider facts, encoded
//!
//! * OpenRouter needs `provider.require_parameters=true` and reasoning **disabled**;
//! * the Messages API has no logprobs, so `sample` only — and it may reject a temperature;
//! * OpenAI reasoning models have no logprobs and take `max_completion_tokens`, not `max_tokens`;
//! * Together and Fireworks cap `top_logprobs` at about 5;
//! * Gemini and Azure use non-`/v1` URL shapes, so `HUNCH_CHAT_URL` is shaped per provision.

use serde_json::{json, Map, Value};

/// The Messages API host this module classifies — the wire's own hostname (#562). Spelled once here
/// so the classifier and its tests name the host in a single place.
const MESSAGES_API_HOST: &str = "anthropic.com";

/// The provider class behind the judge's backend URL. Closed on purpose: a new hosted API is a new
/// row in [`classify_provision`] and a decision to make, never a silent fallthrough.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Provision {
    /// `openrouter.ai` — hosted router. Needs `require_parameters` and reasoning off.
    OpenRouter,
    /// The Messages API — no logprobs; `sample` only.
    MessagesApi,
    /// OpenAI direct (`api.openai.com`) on a non-reasoning model.
    OpenAi,
    /// OpenAI direct on a reasoning model (`o1`/`o3`/`o4`/`gpt-5` family): no logprobs, and the
    /// token ceiling is `max_completion_tokens`.
    OpenAiReasoning,
    /// Google Gemini — `:generateContent` URL shape.
    Gemini,
    /// Azure OpenAI — `/openai/deployments/<deployment>/chat/completions?api-version=` shape.
    Azure,
    /// Together — `top_logprobs` capped at 5.
    Together,
    /// Fireworks — `top_logprobs` capped at 5.
    Fireworks,
    /// Anything else: a local vLLM, a gateway, a self-hosted OpenAI-compatible server. The only
    /// class where `deliberate` is legal.
    SelfHosted,
}

impl Provision {
    /// The class's stable spelling, for the `[hunch]` debug line and for tests.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Provision::OpenRouter => "openrouter",
            Provision::MessagesApi => "messages-api",
            Provision::OpenAi => "openai",
            Provision::OpenAiReasoning => "openai-reasoning",
            Provision::Gemini => "gemini",
            Provision::Azure => "azure",
            Provision::Together => "together",
            Provision::Fireworks => "fireworks",
            Provision::SelfHosted => "self-hosted",
        }
    }

    /// Whether this class is a **hosted API** rather than a machine under the operator's control.
    /// Hosted backends get the rate cap ([`DEFAULT_HOSTED_MAX_CONCURRENCY`]); a self-hosted
    /// endpoint already has the operator's own capacity plan and is admitted unbounded.
    #[must_use]
    pub fn is_hosted(self) -> bool {
        !matches!(self, Provision::SelfHosted)
    }

    /// Whether `deliberate` is legal here. It needs an unconstrained reasoning pass, which is a
    /// self-hosted-only affordance (and, on a hosted API, a paid one).
    #[must_use]
    pub fn allows_deliberate(self) -> bool {
        matches!(self, Provision::SelfHosted)
    }

    /// The default admission bound for this class (#562: "default concurrency of about 4 on hosted
    /// backends"). It is **consumed** — see [`crate::judge_child::AdmissionGate`] — not merely
    /// declared.
    #[must_use]
    pub fn default_max_concurrency(self) -> usize {
        if self.is_hosted() {
            DEFAULT_HOSTED_MAX_CONCURRENCY
        } else {
            DEFAULT_SELF_HOSTED_MAX_CONCURRENCY
        }
    }
}

/// The default admission bound for a **hosted** backend (#562's "about 4"). The transport is
/// serialized on one child, so this bounds how many callers may be *admitted* to wait for it —
/// which is what stops the request pile-up #514 warns about (`stdin` pipe fill).
pub const DEFAULT_HOSTED_MAX_CONCURRENCY: usize = 4;

/// A self-hosted endpoint is admitted unbounded: the operator owns its capacity plan.
pub const DEFAULT_SELF_HOSTED_MAX_CONCURRENCY: usize = 0;

/// A URL shape that is **not** the OpenAI-compatible `/v1/chat/completions` default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ChatUrlShape {
    /// `<base>/v1/chat/completions` — Hunch's own default. Nothing is emitted.
    #[default]
    OpenAiCompatible,
    /// Gemini: `<base>/v1beta/models/<model>:generateContent`.
    GeminiGenerateContent,
    /// Azure: `<base>/openai/deployments/<deployment>/chat/completions?api-version=<version>`.
    AzureDeployment,
}

impl ChatUrlShape {
    /// The shape's stable spelling, for the `[hunch]` line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            ChatUrlShape::OpenAiCompatible => "openai-compatible",
            ChatUrlShape::GeminiGenerateContent => "gemini-generate-content",
            ChatUrlShape::AzureDeployment => "azure-deployment",
        }
    }
}

/// Which token ceiling the request body must carry.
///
/// OpenAI's reasoning models **reject** `max_tokens` and require `max_completion_tokens`. Jack does
/// not invent a limit (the value belongs to the caller); it carries the *field name* so the body
/// shaper sends the limit under the right key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TokenLimitField {
    /// `max_tokens` — every OpenAI-compatible provider except the reasoning family.
    #[default]
    MaxTokens,
    /// `max_completion_tokens` — the OpenAI reasoning family.
    MaxCompletionTokens,
}

impl TokenLimitField {
    /// The body field's wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            TokenLimitField::MaxTokens => "max_tokens",
            TokenLimitField::MaxCompletionTokens => "max_completion_tokens",
        }
    }
}

/// The Hunch judging modes this module can select. `auto` is Hunch's own fallback and is never
/// *decided* here — the point of this module is to resolve it ahead of time so a hosted session
/// does not pay Hunch's extra unconstrained probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HunchMode {
    /// Constrained first-token logprobs — the best mode.
    OneToken,
    /// An unconstrained reasoning pass, self-hosted only.
    Deliberate,
    /// 7 votes: the no-logprobs path, 7–50× the cost and coarse probabilities.
    Sample,
}

impl HunchMode {
    /// The mode's wire/env spelling (the same word Hunch's managed `mode` key takes).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            HunchMode::OneToken => "one_token",
            HunchMode::Deliberate => "deliberate",
            HunchMode::Sample => "sample",
        }
    }
}

/// **The seam to the probe cache** (owned by a parallel worker — do not merge the two files).
///
/// This module asks the probe what it has *measured*; the probe module owns measuring and caching
/// it. Every method is a plain fact query, deliberately side-effect-free, so [`choose_mode`] stays
/// a pure function.
///
/// The two methods with default bodies exist so an implementation written before a method was
/// added still compiles: `sample_supported` defaults to `true` (a probe that has not measured a
/// sample failure must not claim one), and `base_url`/`model` default to empty (needed only to
/// *shape* a non-`/v1` URL, which a probe may not care to carry).
pub trait ProviderProbe {
    /// Does the backend return logprobs at all?
    fn logprobs(&self) -> bool;
    /// Does the provider **honour** the constrained-token constraint (rather than ignoring it)?
    fn constraint_honoured(&self) -> bool;
    /// Does the model only *think* — emitting reasoning with no usable first content token?
    fn thinks_only(&self) -> bool;
    /// The provider's own ceiling on `top_logprobs`, when it has one (the measured fact; the
    /// per-class clamp is applied by [`max_top_logprobs_for`]).
    fn max_top_logprobs(&self) -> Option<u8>;
    /// The backend's chat URL shape.
    fn chat_url_shape(&self) -> ChatUrlShape;
    /// Whether `sample` can run here at all. A provider that rejects the multi-vote body, or one
    /// where a sample run has already failed (row (e)), reports `false`.
    fn sample_supported(&self) -> bool {
        true
    }
    /// The backend base URL, for shaping [`ChatUrlShape::GeminiGenerateContent`] /
    /// [`ChatUrlShape::AzureDeployment`]. Empty when the probe does not carry it.
    fn base_url(&self) -> &str {
        ""
    }
    /// The model name, for shaping those same URLs. Empty when the probe does not carry it.
    fn model(&self) -> &str {
        ""
    }
    /// The mode the probe named, verbatim (#562), for the managed config's `mode` key.
    ///
    /// Defaults to `None`, so a probe written before this method existed keeps working and keeps
    /// today's behaviour. `None` means "the probe did not say", which leaves provisioning's mode
    /// alone rather than inventing one.
    fn mode_name(&self) -> Option<&str> {
        None
    }
    /// Whether the probe found **no usable mode at all** (`mode == "unsupported"`).
    ///
    /// #562 requires Hunch be switched off **visibly** in that case. Defaults to `false`: a probe
    /// that never measured anything has not reported an unsupported endpoint, and claiming it had
    /// would turn Hunch off on no evidence.
    fn is_unsupported(&self) -> bool {
        false
    }
}

/// A probe that has measured **nothing**. It is what the spawn uses until the probe cache lands,
/// and it deliberately yields no decision at all ([`plan_for`] returns `None`) rather than the
/// worst available mode: deciding `sample` from ignorance would cost 7–50× per call on a
/// self-hosted box that could have answered in one token.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unprobed;

impl ProviderProbe for Unprobed {
    fn logprobs(&self) -> bool {
        false
    }
    fn constraint_honoured(&self) -> bool {
        false
    }
    fn thinks_only(&self) -> bool {
        false
    }
    fn max_top_logprobs(&self) -> Option<u8> {
        None
    }
    fn chat_url_shape(&self) -> ChatUrlShape {
        ChatUrlShape::OpenAiCompatible
    }
    fn sample_supported(&self) -> bool {
        false
    }
}

/// Why Hunch was turned **off** — row (e). It is never silent: the reason is emitted on the
/// transport's `[hunch]` sink, recorded as the spawn cause, and named in the caller's own
/// failure explanation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OffReason(String);

impl OffReason {
    /// Wrap a human-readable reason.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self(reason.into())
    }

    /// The reason, for the debug line and the spawn cause.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What Jack decided Hunch should do — the whole output of the table.
#[derive(Debug, Clone, PartialEq)]
pub enum JudgeDecision {
    /// Run Hunch, in this mode, with these body/env fragments.
    Run {
        /// The judging mode selected.
        mode: HunchMode,
        /// Whether the constrained verdict token is expected to bind. Case (c) runs `one_token`
        /// with `constrained=false`: the accuracy measurement on OpenRouter's open models says
        /// that is still the right mode.
        constrained: bool,
        /// Extra request-body fields the provider needs (`provider.require_parameters`,
        /// `reasoning.enabled=false`, …). Empty for a provider with no requirement.
        extra_body: Value,
        /// The provider's `top_logprobs` ceiling to send, already clamped.
        max_top_logprobs: Option<u8>,
        /// The `HUNCH_CHAT_URL` override for a non-`/v1` provider shape.
        chat_url: Option<String>,
        /// Which token-ceiling field the body must carry (`max_completion_tokens` on OpenAI
        /// reasoning models).
        token_limit: TokenLimitField,
    },
    /// Hunch is **off** for this session, with a reason. Never silent.
    Off {
        /// Why.
        reason: OffReason,
    },
}

impl JudgeDecision {
    /// The mode this decision runs, or `None` when it is off.
    #[must_use]
    pub fn mode(&self) -> Option<HunchMode> {
        match self {
            JudgeDecision::Run { mode, .. } => Some(*mode),
            JudgeDecision::Off { .. } => None,
        }
    }

    /// The off reason, or `None` when Hunch runs.
    #[must_use]
    pub fn off_reason(&self) -> Option<&OffReason> {
        match self {
            JudgeDecision::Run { .. } => None,
            JudgeDecision::Off { reason } => Some(reason),
        }
    }
}

/// Classify the backend behind `url` (and, only for the OpenAI reasoning subclass, `model`).
///
/// Pure and table-driven over the **host suffix** and the **path shape**, so no network is needed
/// and a fixture URL decides the same way a live one does. `model` is consulted for exactly one
/// thing: telling an OpenAI **reasoning** model (no logprobs, `max_completion_tokens`) from an
/// ordinary one. Everything unrecognized is [`Provision::SelfHosted`] — the class where
/// `deliberate` is legal — because a URL Jack cannot classify is, by definition, an endpoint the
/// operator runs.
#[must_use]
pub fn classify_provision(url: &str, model: &str) -> Provision {
    let (host, path) = split_url(url);
    // Azure FIRST: its host is `*.openai.azure.com`, so an `openai` host check before this would
    // misclassify every Azure deployment as OpenAI direct — and then send the wrong token field.
    if is_azure(&host, &path) {
        return Provision::Azure;
    }
    if is_host(&host, "openrouter.ai") {
        return Provision::OpenRouter;
    }
    if is_gemini(&host, &path) {
        return Provision::Gemini;
    }
    if is_host(&host, MESSAGES_API_HOST) {
        return Provision::MessagesApi;
    }
    if is_host(&host, "together.ai") || is_host(&host, "together.xyz") {
        return Provision::Together;
    }
    if is_host(&host, "fireworks.ai") {
        return Provision::Fireworks;
    }
    if is_host(&host, "openai.com") {
        return if is_openai_reasoning(model) {
            Provision::OpenAiReasoning
        } else {
            Provision::OpenAi
        };
    }
    Provision::SelfHosted
}

/// Split a URL into its **lowercased host** (no userinfo, no port) and its **lowercased path +
/// query**. Robust enough for classification: a URL-shaped string with no scheme is treated as
/// host+path, which is what a bare `localhost:8000/v1` is.
fn split_url(url: &str) -> (String, String) {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(at) => (&rest[..at], &rest[at..]),
        None => (rest, ""),
    };
    (
        strip_authority(authority).to_ascii_lowercase(),
        path.to_ascii_lowercase(),
    )
}

/// Drop userinfo and port from an authority. An IPv6 literal is bracketed, so its colons are not
/// a port separator.
fn strip_authority(authority: &str) -> &str {
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.starts_with('[') {
        return host
            .split_once(']')
            .map_or(host, |(inner, _)| &host[..=inner.len()]);
    }
    match host.rsplit_once(':') {
        Some((name, port)) if port.chars().all(|c| c.is_ascii_digit()) && !port.is_empty() => name,
        _ => host,
    }
}

/// Does `host` equal `suffix` or end with `.<suffix>`? A suffix match on the **label boundary**,
/// so `notopenai.com` is never OpenAI.
fn is_host(host: &str, suffix: &str) -> bool {
    host == suffix
        || host
            .strip_suffix(suffix)
            .is_some_and(|head| head.ends_with('.'))
}

/// Azure: either the deployment path shape or one of Azure's OpenAI host suffixes.
fn is_azure(host: &str, path: &str) -> bool {
    path.contains("/openai/deployments/")
        || host.contains(".openai.azure.com")
        || host.ends_with(".azure-api.net")
        || host.ends_with(".cognitiveservices.azure.com")
        || host.ends_with(".openai.azure.us")
}

/// Gemini: the `:generateContent` verb, the `v1beta` models path, or Google's generative host.
fn is_gemini(host: &str, path: &str) -> bool {
    host.contains("generativelanguage")
        || path.contains(":generatecontent")
        || (path.contains("/v1beta/models") && host.contains("google"))
}

/// The model-name prefixes of OpenAI's **reasoning** family. Spelled once, because two different
/// questions read them: [`is_openai_reasoning`] (which OpenAI class a direct call is) and
/// [`model_reasons`] (whether the judge needs the thinking off-switch).
const OPENAI_REASONING_PREFIXES: [&str; 6] = ["o1", "o3", "o4", "gpt-5", "gpt5", "gpt-6"];

/// The model-name prefixes that are **known to think before answering**, on any wire.
///
/// This is an allowlist, not a taxonomy: a name here is one whose thinking pass is a measured
/// hazard for a one-token verdict, and it is extended by naming a family rather than by guessing
/// from a name's shape. Only a *suffix* of the name is inspected (a router's `vendor/model` is
/// tolerated), and the families named are the ones that emit reasoning before content: QwQ,
/// DeepSeek-R, Magistral, gpt-oss, the GLM-Z and Kimi thinking variants. A backend not named here
/// keeps today's behaviour exactly — see [`backend_is_known_to_reason`] for why the fallback is
/// gated this way.
///
/// Qwen is deliberately **not** a row here: it is a family with a version rule, handled by
/// [`is_qwen_thinker`]. Spelling `qwen3` missed `Qwen4-35B-A3B-uncensored` the moment Qwen4
/// shipped, and the judge silently went back to spending its whole budget on a reasoning pass —
/// which is a defect each new major would otherwise re-open.
const REASONING_MODEL_PREFIXES: [&str; 6] =
    ["qwq", "deepseek-r", "magistral", "gpt-oss", "glm-z", "kimi"];

/// Does the name contain a Qwen model of major version **3 or newer** — the generations whose chat
/// template thinks before it answers?
///
/// The rule is the family and its floor, not a list of majors: `qwen3`, `qwen4`, `qwen-4` and a
/// router's `qwen/qwen4-…` all match, and the next major needs no row. The floor is load-bearing in
/// the other direction — `gte-Qwen2-1.5B-instruct` is an *embedder* of major 2 and correctly stays
/// out, since it never answers a verdict at all.
fn is_qwen_thinker(base: &str) -> bool {
    let Some(after) = base.find("qwen").map(|at| &base[at + "qwen".len()..]) else {
        return false;
    };
    let major: String = after
        .trim_start_matches(['-', '_', '.'])
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    major.parse::<u32>().is_ok_and(|major| major >= 3)
}

/// Does the model name belong to OpenAI's **reasoning** family? Name sniffing is confined to this
/// one subclass (every other class is decided by host/path alone), and it tolerates a router's
/// `vendor/model` spelling.
fn is_openai_reasoning(model: &str) -> bool {
    let trimmed = model.trim().to_ascii_lowercase();
    let base = trimmed.rsplit('/').next().unwrap_or(&trimmed);
    OPENAI_REASONING_PREFIXES
        .iter()
        .any(|prefix| base.starts_with(prefix))
        || base.contains("reasoning")
}

/// Does the model name belong to a family that is **known to think before answering**?
///
/// Everything [`is_openai_reasoning`] already accepts counts here as well, because the same name
/// that makes a *direct* call the `OpenAiReasoning` class is a reasoning model behind a router too:
/// `openrouter/openai/o3-mini` and an Azure deployment of it classify as `OpenRouter` / `Azure`,
/// yet they think exactly the same way. Layering on `is_openai_reasoning` (rather than repeating a
/// prefix list) is deliberate — it keeps `classify_provision` the sole owner of that name rule, so
/// the two can never drift.
///
/// `thinking` anywhere in the name is the loose net for a spelling no list here predicts.
fn model_reasons(model: &str) -> bool {
    let trimmed = model.trim().to_ascii_lowercase();
    let base = trimmed.rsplit('/').next().unwrap_or(&trimmed);
    is_openai_reasoning(model)
        || is_qwen_thinker(base)
        || REASONING_MODEL_PREFIXES
            .iter()
            .any(|prefix| base.starts_with(prefix))
        || base.contains("thinking")
}

/// #802: is this backend **known to reason**, so the judge must be told to stop thinking?
///
/// Two independent sources, either of which is enough: the probe measured `thinks_only` (the
/// backend emits reasoning with no usable first content token), or the model name is on the
/// [`REASONING_MODEL_PREFIXES`] allowlist. A backend neither source names is *not* known to
/// reason, and the spawn then keeps today's behaviour byte-for-byte — an unproven off-switch is a
/// wire change on every judge call, and `chat_template_kwargs` is harmless on most templates but
/// not free to assume.
#[must_use]
pub fn backend_is_known_to_reason(
    provision: Provision,
    model: &str,
    probe: Option<&dyn ProviderProbe>,
) -> bool {
    if probe.is_some_and(ProviderProbe::thinks_only) {
        return true;
    }
    // The `OpenAiReasoning` class is itself a name verdict (`is_openai_reasoning` decided it), so
    // reading it keeps a provision classified by the caller authoritative even with no model string.
    provision == Provision::OpenAiReasoning || model_reasons(model)
}

/// The extra request-body fields a provider requires, as an exact JSON object.
///
/// * **OpenRouter** needs `provider.require_parameters=true` (so the router only considers
///   providers that support what we asked for) and reasoning **disabled** (so the first token is a
///   verdict, not a thought).
/// * *Nothing else* adds a body field today. A provider with a requirement that Jack does not yet
///   encode is a row to add, not a guess to make.
#[must_use]
pub fn extra_body_for(provision: Provision) -> Value {
    match provision {
        Provision::OpenRouter => json!({
            "provider": { "require_parameters": true },
            "reasoning": { "enabled": false }
        }),
        _ => Value::Object(Map::new()),
    }
}

/// #679: the token budget a judge call needs **when it cannot be asked to stop thinking first**, so
/// a reasoning model cannot spend the whole ceiling before emitting any content token.
///
/// The measurement behind it (issue #679, note 35226): against a reasoning judge model, a probe with
/// `max_tokens=20` came back `finish_reason=length` with `content=null` — the entire budget went to
/// reasoning and no verdict token was ever produced — while `max_tokens=400` returned `Yes.`. The
/// same shape cost the maze rewriter a 5000-token budget with empty content (#640 notes 35103/35111).
///
/// So a "small" judge ceiling is not a cheap verdict on a thinking model, it is **no verdict**: it
/// converts a reachable judge into a reported failure. This floor is the smallest budget observed to
/// leave room for a content token after the reasoning pass. Prefer [`thinking_off_body`] where the
/// provider supports it; this is the fallback for the ones that do not.
pub const JUDGE_REASONING_BUDGET_TOKENS: u32 = 512;

/// #679: the request-body fragment that turns **thinking off** for a chat-completions call, so the
/// judge's budget goes to its verdict instead of to a reasoning pass that emits no content.
///
/// `chat_template_kwargs: {"enable_thinking": false}` is the *measured* off-switch on this wire —
/// `reasoning_effort` was measured NOT to be it (it raised output tokens, 548 vs 372 median; see
/// `jack_provider`'s `encode_request_with_thinking` and the #597/#640 notes).
///
/// The field is what a **chat-templated, OpenAI-compatible** endpoint understands. A provision whose
/// wire is not that shape (the Messages API, `:generateContent`) has no template kwargs to set, so
/// this returns an empty object for it and the caller must fall back to
/// [`JUDGE_REASONING_BUDGET_TOKENS`] rather than sending a field the endpoint would reject.
#[must_use]
pub fn thinking_off_body(provision: Provision) -> Value {
    match provision {
        // The OpenAI-compatible chat shapes, including a self-hosted box (vLLM/llama.cpp/SGLang),
        // which is exactly where the coin-flip reasoning model in #679 lives.
        Provision::OpenRouter
        | Provision::OpenAi
        | Provision::OpenAiReasoning
        | Provision::Azure
        | Provision::Together
        | Provision::Fireworks
        | Provision::SelfHosted => json!({ "chat_template_kwargs": { "enable_thinking": false } }),
        // Shapes with no chat template to switch: the budget fallback is the only lever.
        Provision::Gemini | Provision::MessagesApi => Value::Object(Map::new()),
    }
}

/// The provider's own ceiling on `top_logprobs`, applied to what the probe measured.
///
/// Together and Fireworks cap at about 5 (#562); a value above the cap is rejected or silently
/// truncated there, so Jack sends the cap rather than letting the provider decide.
#[must_use]
pub fn max_top_logprobs_for(provision: Provision, measured: Option<u8>) -> Option<u8> {
    measured.map(|value| match provision {
        Provision::Together | Provision::Fireworks => value.min(PROVIDER_TOP_LOGPROBS_CAP),
        _ => value,
    })
}

/// The `top_logprobs` cap on Together and Fireworks (#562: "about 5").
pub const PROVIDER_TOP_LOGPROBS_CAP: u8 = 5;

/// The `HUNCH_CHAT_URL` override for a non-`/v1` provider shape, or `None` for the OpenAI-compatible
/// default (which Hunch already builds, so emitting a URL would be a wire change with no reason).
///
/// * **Gemini** — `…/v1beta/models/<model>:generateContent`; a trailing `/v1` or `/v1beta` on the
///   base is normalized away first, because the base is a host for one deployment and a versioned
///   prefix for another.
/// * **Azure** — `…/openai/deployments/<deployment>/chat/completions?api-version=<version>`, where
///   the deployment is taken from the base path when it already names one (else from the model) and
///   the api-version from the base query (else [`DEFAULT_AZURE_API_VERSION`]).
#[must_use]
pub fn chat_url_for(shape: ChatUrlShape, base_url: &str, model: &str) -> Option<String> {
    let base = base_url.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    match shape {
        ChatUrlShape::OpenAiCompatible => None,
        ChatUrlShape::GeminiGenerateContent => {
            let model = model.trim();
            if model.is_empty() {
                return None;
            }
            let mut root = base;
            for version in ["/v1beta/openai", "/v1beta", "/v1"] {
                if let Some(stripped) = root.strip_suffix(version) {
                    root = stripped;
                    break;
                }
            }
            Some(format!(
                "{root}/v1beta/models/{}:generateContent",
                model.trim_start_matches("models/")
            ))
        }
        ChatUrlShape::AzureDeployment => {
            let (path_part, query) = match base.split_once('?') {
                Some((path, query)) => (path, query),
                None => (base, ""),
            };
            let version = query
                .split('&')
                .find_map(|pair| pair.strip_prefix("api-version="))
                .filter(|value| !value.is_empty())
                .unwrap_or(DEFAULT_AZURE_API_VERSION);
            // A base that already names its deployment is used as-is; only the operation and the
            // api-version are appended.
            let (root, deployment) = match path_part.find("/openai/deployments/") {
                Some(at) => {
                    let head = &path_part[..at];
                    let tail = &path_part[at + "/openai/deployments/".len()..];
                    let deployment = tail.split('/').next().unwrap_or("");
                    (head, deployment.to_string())
                }
                None => (path_part, model.trim().to_string()),
            };
            if deployment.is_empty() {
                return None;
            }
            Some(format!(
                "{root}/openai/deployments/{deployment}/chat/completions?api-version={version}"
            ))
        }
    }
}

/// The `api-version` an Azure deployment URL gets when the base URL names none.
pub const DEFAULT_AZURE_API_VERSION: &str = "2024-10-21";

/// **The decision table**, rows (a)–(e), as one pure match.
///
/// Read in the table's own order, which is the order of the evidence:
///
/// 1. (a) the constraint bound **and** logprobs arrive → `one_token`, `constrained=true`.
/// 2. (b) the model only thinks → `deliberate` **if this provision allows it** (self-hosted). A
///    hosted thinks-only model cannot deliberate, so it falls through to the logprob rows.
/// 3. (c) the constraint was ignored **but** logprobs arrive → `one_token`, `constrained=false`.
///    Measured on OpenRouter's open models at 98.8%/99.6%, so this is not a degraded guess.
/// 4. (d) no logprobs → `sample`.
/// 5. (e) `sample` cannot run (or has already failed) → **off**, with the reason.
#[must_use]
pub fn choose_mode(p: Provision, probe: &dyn ProviderProbe) -> JudgeDecision {
    let logprobs = probe.logprobs();
    // (a)
    if probe.constraint_honoured() && logprobs {
        return run(p, HunchMode::OneToken, true, probe);
    }
    // (b)
    if probe.thinks_only() && p.allows_deliberate() {
        return run(p, HunchMode::Deliberate, false, probe);
    }
    // (b) on a hosted provider: `deliberate` is not legal there, so the row that applies is the
    // logprob one below — a thinking model on a hosted API reports no first-token logprobs anyway.
    // (c)
    if logprobs {
        return run(p, HunchMode::OneToken, false, probe);
    }
    // (d)
    if probe.sample_supported() {
        return run(p, HunchMode::Sample, false, probe);
    }
    // (e)
    JudgeDecision::Off {
        reason: OffReason::new(sample_unavailable_reason(p, probe)),
    }
}

impl From<Provision> for TokenLimitField {
    fn from(provision: Provision) -> Self {
        match provision {
            Provision::OpenAiReasoning => TokenLimitField::MaxCompletionTokens,
            _ => TokenLimitField::MaxTokens,
        }
    }
}

/// Assemble a [`JudgeDecision::Run`] with the provider's fragments already applied.
///
/// The facts are read again here rather than passed as an argument list: [`ProviderProbe`] is
/// fact-only and side-effect-free, so a second read is the same read, and the alternative — a
/// struct of eight positional fields — is exactly the shape a wrong-order call gets silently.
fn run(
    provision: Provision,
    mode: HunchMode,
    constrained: bool,
    probe: &dyn ProviderProbe,
) -> JudgeDecision {
    let chat_url = chat_url_for(probe.chat_url_shape(), probe.base_url(), probe.model());
    JudgeDecision::Run {
        mode,
        constrained,
        extra_body: extra_body_for(provision),
        max_top_logprobs: max_top_logprobs_for(provision, probe.max_top_logprobs()),
        chat_url,
        token_limit: TokenLimitField::from(provision),
    }
}

/// Row (e)'s human-readable reason: it must say which class, what was missing, and what to do —
/// an off judge with no explanation is the silent failure the record forbids.
fn sample_unavailable_reason(provision: Provision, probe: &dyn ProviderProbe) -> String {
    let mut why = format!(
        "provider-auto: no usable Hunch mode on {} — the probe reports no logprobs ({}) and no \
         working sample path ({})",
        provision.as_str(),
        if probe.logprobs() {
            "logprobs=yes"
        } else {
            "logprobs=no"
        },
        if probe.sample_supported() {
            "sample=ok"
        } else {
            "sample=unavailable"
        }
    );
    match provision {
        Provision::MessagesApi => why.push_str(
            "; the Messages API serves no logprobs, so sample is the only path — set JACK_JUDGE_MODEL to a \
             provider that returns logprobs, or run a self-hosted judge",
        ),
        Provision::OpenAiReasoning => why.push_str(
            "; an OpenAI reasoning model serves no logprobs — set JACK_JUDGE_MODEL to a \
             non-reasoning model on the same provider, or run a self-hosted judge",
        ),
        _ => why.push_str("; the judge is off for this session, not failing"),
    }
    why
}

/// Apply row (e) **after the fact**: a `sample` run that failed turns Hunch off, visibly.
///
/// The decision table can know ahead that `sample` is unsupported (row (e) via the probe); it
/// cannot know that a sample run *fails* until one does. This is that second entry into row (e),
/// kept pure so the caller supplies the observed cause and the reason still names it.
#[must_use]
pub fn off_after_sample_failure(cause: &str) -> JudgeDecision {
    JudgeDecision::Off {
        reason: OffReason::new(format!(
            "provider-auto: Hunch turned off — the sample mode (the no-logprobs path) failed: \
             {cause}"
        )),
    }
}

/// The **separate judge model** suggestion for a decision that landed on `sample`, or `None`.
///
/// #562 asks for a judge model distinct from the session's own, and the reason is cost: `sample`
/// is the no-logprobs path at 7–50× per call. The knob already exists
/// (`JACK_JUDGE_MODEL`, read by [`crate::judge::judge_config`] and preferred over the session model
/// by the child's spawn) — what was missing was any path that *says* so at the moment the expensive
/// mode is chosen. This is that path, kept pure and beside the table so the recommendation cannot
/// drift from the row that makes it necessary.
///
/// `None` means "say nothing": either the mode is cheap already, or nothing about this class is
/// grounded enough to recommend a model. A guessed model name is worse than silence — it would be
/// advice the reader cannot distinguish from a measured one.
///
/// Grounded in this module's own measurement (see row (c) above): unconstrained `one_token` on
/// hosted open models was measured at 98.8% / 99.6%, so the cheaper path really does hold there.
/// The Messages API returns no logprobs at all, so **no** model on it leaves the sample path — the
/// honest advice there is a different endpoint, not a different model.
#[must_use]
pub fn separate_judge_model_advice(
    provision: Provision,
    decision: &JudgeDecision,
) -> Option<&'static str> {
    if decision.mode() != Some(HunchMode::Sample) {
        return None;
    }
    match provision {
        Provision::OpenAiReasoning => Some(
            "set JACK_JUDGE_MODEL to a non-reasoning model on the same provider: a reasoning model \
             serves no logprobs, so every call takes the sample path",
        ),
        Provision::MessagesApi => Some(
            "this API serves no logprobs, so no model on it leaves the sample path — set \
             JACK_JUDGE_MODEL to a model on a provider that returns logprobs, or run a self-hosted \
             judge",
        ),
        Provision::OpenRouter => Some(
            "set JACK_JUDGE_MODEL to one of the router's open models: those were measured reaching \
             one-token unconstrained, which the sample path cannot match for cost",
        ),
        _ => None,
    }
}

/// The `HUNCH_*` environment fragments for a decision — the **seam** hunch-dev defined for
/// Hunch v2.3.0.
///
/// The names are Hunch's to read (`HUNCH_CONSTRAINED`, `HUNCH_MAX_TOP_LOGPROPS`,
/// `HUNCH_EXTRA_BODY`, `HUNCH_CHAT_URL`); Jack's side is producing them, which this function does
/// as exact, testable data. An **off** decision produces no fragments at all — the spawn records
/// the reason instead.
///
/// A fragment is emitted only when it says something the child would not already assume: no
/// `HUNCH_CONSTRAINED=true` noise for a plain `one_token`, no empty `HUNCH_EXTRA_BODY`.
#[must_use]
pub fn env_fragments(decision: &JudgeDecision) -> Vec<(&'static str, String)> {
    let JudgeDecision::Run {
        constrained,
        extra_body,
        max_top_logprobs,
        chat_url,
        ..
    } = decision
    else {
        return Vec::new();
    };
    let mut fragments = Vec::new();
    if !constrained {
        fragments.push((HUNCH_CONSTRAINED_ENV, "false".to_string()));
    }
    if let Some(cap) = max_top_logprobs {
        fragments.push((HUNCH_MAX_TOP_LOGPROPS_ENV, cap.to_string()));
    }
    if extra_body.as_object().is_some_and(|body| !body.is_empty()) {
        // Serialization of a Value built here cannot fail; falling back to an empty fragment keeps
        // this total without an unwrap in a path that must stay fail-open.
        let text = serde_json::to_string(extra_body).unwrap_or_default();
        if !text.is_empty() {
            fragments.push((HUNCH_EXTRA_BODY_ENV, text));
        }
    }
    if let Some(url) = chat_url {
        fragments.push((HUNCH_CHAT_URL_ENV, url.clone()));
    }
    fragments
}

/// Hunch's constrained/not flag (#562: arrives in Hunch v2.3.0).
pub const HUNCH_CONSTRAINED_ENV: &str = "HUNCH_CONSTRAINED";
/// Hunch's `top_logprobs` ceiling (#562: arrives in Hunch v2.3.0).
pub const HUNCH_MAX_TOP_LOGPROPS_ENV: &str = "HUNCH_MAX_TOP_LOGPROPS";
/// Hunch's extra request-body fields, as JSON (#562: arrives in Hunch v2.3.0).
pub const HUNCH_EXTRA_BODY_ENV: &str = "HUNCH_EXTRA_BODY";
/// Hunch's chat-URL override for non-`/v1` shapes (#562: arrives in Hunch v2.3.0).
pub const HUNCH_CHAT_URL_ENV: &str = "HUNCH_CHAT_URL";

/// Everything the spawn needs for one session: the class, the decision, the fragments to inject,
/// and the admission bound.
#[derive(Debug, Clone, PartialEq)]
pub struct ActivePlan {
    /// The provider class the backend URL falls in.
    pub provision: Provision,
    /// What Hunch should do.
    pub decision: JudgeDecision,
    /// The `HUNCH_*` fragments to add to the child's environment (empty when off).
    pub env: Vec<(&'static str, String)>,
    /// The admission bound consumed by the transport's gate (0 = unbounded).
    pub max_concurrency: usize,
    /// The mode **as the probe spelled it** (#562), for the managed config's `mode` key.
    ///
    /// This is the probe's own word, not [`HunchMode::as_str`]: a future Hunch that names a mode
    /// Jack has never heard of must still be runnable, and re-deriving the spelling would be the
    /// second decision table [`crate::hunch_probe::ProbeResult::env`] warns against. `None` leaves
    /// provisioning's `mode` in place, which is the flag-off and unmeasured behaviour.
    pub mode_name: Option<String>,
}

impl ActivePlan {
    /// The mode the plan runs, or `None` when it turns Hunch off.
    #[must_use]
    pub fn mode(&self) -> Option<HunchMode> {
        self.decision.mode()
    }

    /// One `[hunch]` line that says what was decided and why — the visibility requirement, in one
    /// place so no call site can log a decision differently.
    #[must_use]
    pub fn debug_line(&self) -> String {
        match &self.decision {
            JudgeDecision::Run {
                mode,
                constrained,
                max_top_logprobs,
                chat_url,
                token_limit,
                ..
            } => {
                let line = format!(
                    "provider-auto: provider={} mode={} constrained={constrained} top_logprobs={} \
                     token_field={} chat_url={} concurrency={}",
                    self.provision.as_str(),
                    mode.as_str(),
                    max_top_logprobs.map_or_else(|| "-".to_string(), |cap| cap.to_string()),
                    token_limit.as_str(),
                    chat_url.as_deref().unwrap_or("-"),
                    self.max_concurrency,
                );
                // Only a decision that actually took the expensive path carries a suggestion, so
                // the common line stays exactly as it was.
                match separate_judge_model_advice(self.provision, &self.decision) {
                    Some(advice) => format!("{line} judge_model={advice}"),
                    None => line,
                }
            }
            JudgeDecision::Off { reason } => {
                format!("provider-auto: HUNCH OFF — {}", reason.as_str())
            }
        }
    }
}

/// The flag: **default OFF** (`JACK_JUDGE_PROVIDER_AUTO`, `jack_config::JUDGE_PROVIDER_AUTO_KEYS`).
///
/// Uses the shared truthy set (`{1,true,yes,on}`, case-insensitive) — the `JACK_DYN_MEM_DEBUG`
/// precedent for a default-off switch — so absent, blank, falsy, or a typo all keep today's spawn.
#[must_use]
pub fn provider_auto_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    crate::debug::truthy(get(jack_config::JUDGE_PROVIDER_AUTO_KEYS).as_deref())
}

/// The flag, read from the process environment.
#[must_use]
pub fn provider_auto_enabled() -> bool {
    provider_auto_enabled_from(jack_config::env_first_set)
}

/// #679/#802: the thinking-off fragment as an env pair, when this backend has a chat template to
/// switch and no fragment for [`HUNCH_EXTRA_BODY_ENV`] is already on the wire.
///
/// Split out of [`env_with_thinking_off`] so the fragment can be reached with **no plan at all**
/// (#802): with the provider-auto flag off there is no [`ActivePlan`], but the thinking pass is
/// still there and still eats the whole one-token budget.
///
/// #802: the thinking-off fragment gated on the backend being **known to reason**.
///
/// The gate lives here, not in [`thinking_off_body`], because the two callers sit on opposite
/// sides of it. The plan path (#679) has a measurement and runs only with the flag on, so it keeps
/// its pre-#802 unconditional behaviour on every chat shape — see [`thinking_off_fragment_ungated`]
/// and [`env_with_thinking_off`], which does not call this. The plan-less path (#802) has no
/// measurement and runs on every default-configuration spawn, so it must be able to say what it is
/// sure of.
///
/// `None` for a backend neither source names, so a backend that rejects `chat_template_kwargs`
/// keeps today's wire exactly.
#[must_use]
pub fn thinking_off_fragment(
    provision: Provision,
    model: &str,
    probe: Option<&dyn ProviderProbe>,
    already_set: bool,
) -> Option<(&'static str, String)> {
    if !backend_is_known_to_reason(provision, model, probe) {
        return None;
    }
    thinking_off_fragment_ungated(provision, already_set)
}

/// The thinking-off fragment for a provision, with no knowledge gate — the #679 behaviour.
///
/// `None` when `already_set` (an `HUNCH_EXTRA_BODY` is already on the wire) or when the provision
/// has no chat template to switch (Gemini, the Messages API carry an empty body), which is the
/// budget's job alone.
#[must_use]
pub fn thinking_off_fragment_ungated(
    provision: Provision,
    already_set: bool,
) -> Option<(&'static str, String)> {
    if already_set {
        return None;
    }
    let body = thinking_off_body(provision);
    if body.as_object().is_none_or(|body| body.is_empty()) {
        return None;
    }
    serde_json::to_string(&body)
        .ok()
        .map(|text| (HUNCH_EXTRA_BODY_ENV, text))
}

/// #679: the plan's `env`, with the thinking-off fragment added when the provision has a chat
/// template to switch off.
///
/// A fragment already present for [`HUNCH_EXTRA_BODY_ENV`] wins: merging JSON would silently
/// rewrite a field the decision table deliberately set (OpenRouter's `reasoning.enabled=false`), and
/// two values for one env key is a latent bug. Hunch forwards whatever is here into its model
/// request, so an appended object reaches the judge's own call.
///
/// **Not** gated on knowledge: this path has already paid for a measurement and is only reached
/// with the flag on, so it keeps #679's unconditional fragment on every chat shape — gating it
/// here would silently drop the switch from a flag-on session whose model the allowlist does not
/// name, which is the very regression #802 is about.
fn env_with_thinking_off(
    provision: Provision,
    decision: &JudgeDecision,
) -> Vec<(&'static str, String)> {
    let mut env = env_fragments(decision);
    let already_set = env.iter().any(|(key, _)| *key == HUNCH_EXTRA_BODY_ENV);
    let fragment = thinking_off_fragment_ungated(provision, already_set);
    env.extend(fragment);
    env
}

/// #802: the thinking-off fragment for the spawn to apply **without** a plan.
///
/// When `JACK_JUDGE_PROVIDER_AUTO` is off there is no [`ActivePlan`] — but a reasoning backend
/// still spends a one-token verdict budget thinking, so the off-switch must reach the child anyway.
/// The flag-off path deliberately does **not** probe (that is the flag's own cost promise), so the
/// gate here is the model-name allowlist alone ([`backend_is_known_to_reason`] with no probe). An
/// `HUNCH_EXTRA_BODY` the deployment already set is left alone.
///
/// `model` is the model the caller is about to spawn with — the spawn's own `cfg.model` /
/// `session_model`, because [`classify_provision`] and the allowlist both read a name and
/// `JACK_MODEL` is only the last of the spawn's three fallbacks. `None` falls back to the same env
/// names the spawn does.
#[must_use]
pub fn thinking_off_fragment_from_env(
    get: impl Fn(&str) -> Option<String>,
    model: Option<&str>,
) -> Option<(&'static str, String)> {
    let named = |key: &str| get(key).filter(|value| !value.trim().is_empty());
    // The precedence `inherited_backend_env` applies: an explicit Hunch-native backend wins over
    // Jack's own gateway. The managed config file outranks both, but it is not readable here — and
    // a deployment that names a backend at all names it in one of these two places.
    let url = named(crate::judge_child::HUNCH_BACKEND_URL_ENV)
        .or_else(|| jack_config::first_set(&get, jack_config::BASE_URL_KEYS))?;
    let model = model
        .map(str::to_string)
        .or_else(|| jack_config::first_set(&get, jack_config::JUDGE_MODEL_KEYS))
        .or_else(|| jack_config::first_set(&get, jack_config::MODEL_KEYS))
        .unwrap_or_default();
    let provision = classify_provision(&url, &model);
    let already_set = get(HUNCH_EXTRA_BODY_ENV).is_some_and(|value| !value.trim().is_empty());
    thinking_off_fragment(provision, &model, None, already_set)
}

/// The plan for a classified provision and a measured probe — the whole feature, pure.
///
/// `None` when the probe has measured nothing ([`Unprobed`]): selecting `sample` from ignorance
/// would cost 7–50× per call, so an unprobed session keeps Hunch's own default instead.
#[must_use]
pub fn plan_for(provision: Provision, probe: &dyn ProviderProbe) -> Option<ActivePlan> {
    let decision = choose_mode(provision, probe);
    // Row (e): no plan. The caller records the reason from `choose_mode` itself, so the off path
    // is visible rather than a `None` with no explanation.
    decision.mode()?;
    Some(ActivePlan {
        provision,
        // #679: the judge's own model request must not spend its budget thinking. The off-switch is
        // appended here (rather than folded into `extra_body_for`) so the decision table's exact
        // values stay byte-stable for the rows that assert them; `plan.env` is what the child is
        // actually spawned with, so this is the seam that reaches the model.
        env: env_with_thinking_off(provision, &decision),
        max_concurrency: provision.default_max_concurrency(),
        mode_name: probe.mode_name().map(str::to_string),
        decision,
    })
}

/// The plan for the **current** environment, or `None` when the flag is off, no backend URL is
/// configured, or no probe has measured anything yet.
///
/// `index` is the probe cache's lookup — the parallel worker's seam in this direction. Until it
/// lands, [`Unprobed`] is what the spawn sees, which yields `None` and a visible
/// "not selected" line rather than a wrong mode.
#[must_use]
pub fn active_plan(
    get: impl Fn(&str) -> Option<String>,
    index: impl FnOnce(Provision, &str, &str) -> Option<Box<dyn ProviderProbe>>,
) -> Option<ActivePlan> {
    match provider_choice(get, index) {
        ProviderChoice::Run(plan) => Some(plan),
        ProviderChoice::Disabled | ProviderChoice::Unmeasured | ProviderChoice::Off(_) => None,
    }
}

/// What the transport should do about Hunch, resolved **once** per session.
///
/// It is deliberately four states rather than `Option`: "the feature is off", "nothing has been
/// measured", "the table says run" and "the table says off, and here is why" are four different
/// things, and collapsing them into `Option` is how an unmeasured session would get a mode it
/// never measured — or how row (e) would go silent.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderChoice {
    /// The flag is off ([`provider_auto_enabled`]): the spawn is **byte-identical** to today.
    Disabled,
    /// The flag is on but nothing is known yet — no backend URL, or the probe cache has no result
    /// for this `(backend_url, model, hunch_version)`. Inject nothing and leave Hunch's own default
    /// in place; a mode chosen from ignorance would pick `sample` at 7–50× the cost.
    Unmeasured,
    /// Row (e): Hunch is **off** for this session, with a reason that must be emitted.
    Off(OffReason),
    /// Run Hunch with this plan.
    Run(ActivePlan),
}

impl ProviderChoice {
    /// The plan, when this is a run.
    #[must_use]
    pub fn plan(&self) -> Option<&ActivePlan> {
        match self {
            ProviderChoice::Run(plan) => Some(plan),
            _ => None,
        }
    }

    /// The off reason, when row (e) applies.
    #[must_use]
    pub fn off_reason(&self) -> Option<&OffReason> {
        match self {
            ProviderChoice::Off(reason) => Some(reason),
            _ => None,
        }
    }

    /// Whether this choice changes the spawn **at all**. `Disabled` and `Unmeasured` both leave
    /// today's spawn untouched, which is the byte-identical property in one predicate.
    #[must_use]
    pub fn is_inert(&self) -> bool {
        matches!(self, ProviderChoice::Disabled | ProviderChoice::Unmeasured)
    }

    /// The admission bound for this choice: the hosted-backend cap on a run, none otherwise.
    #[must_use]
    pub fn max_concurrency(&self) -> usize {
        self.plan().map_or(0, |plan| plan.max_concurrency)
    }
}

/// The selection for a classified provision and a **measured** probe: the table, plus the flag and
/// the "nothing measured" state. This is the whole of [`choose_mode`] plus its two preconditions.
#[must_use]
pub fn choose_provider(provision: Provision, probe: Option<&dyn ProviderProbe>) -> ProviderChoice {
    match probe {
        None => ProviderChoice::Unmeasured,
        Some(probe) => {
            // #562: the probe measured nothing this endpoint can do. Switching Hunch off here — as
            // an explicit `Off` carrying the reason, never a silent `Unmeasured` — is the
            // requirement that gated behaviour is visible. Left unchecked, the decision table below
            // would fall through to its last row and run a mode the endpoint cannot support, paying
            // for judgements that can only fail.
            if probe.is_unsupported() {
                return ProviderChoice::Off(OffReason::new(
                    "the Hunch probe found no judging mode this endpoint supports",
                ));
            }
            match choose_mode(provision, probe) {
                JudgeDecision::Run { .. } => match plan_for(provision, probe) {
                    Some(plan) => ProviderChoice::Run(plan),
                    // `plan_for` and `choose_mode` read the same probe, so this arm is unreachable;
                    // it is written as `Unmeasured` rather than a panic because a diagnostic path
                    // must never be able to take the judge down.
                    None => ProviderChoice::Unmeasured,
                },
                JudgeDecision::Off { reason } => ProviderChoice::Off(reason),
            }
        }
    }
}

/// Resolve the selection from Jack's own environment through a caller-supplied getter and a probe
/// index — the pure, testable core of [`provider_choice_from_env`].
#[must_use]
pub fn provider_choice(
    get: impl Fn(&str) -> Option<String>,
    index: impl FnOnce(Provision, &str, &str) -> Option<Box<dyn ProviderProbe>>,
) -> ProviderChoice {
    if !provider_auto_enabled_from(|keys| jack_config::first_set(&get, keys)) {
        return ProviderChoice::Disabled;
    }
    let Some(url) = jack_config::first_set(&get, jack_config::BASE_URL_KEYS) else {
        return ProviderChoice::Unmeasured;
    };
    // **`JACK_JUDGE_MODEL` wins**, matching the model the child actually runs: the spawn resolves
    // `cfg.model.or(session_model)` (`judge_child.rs`), where `cfg.model` *is* `JACK_JUDGE_MODEL`.
    // Reading the session model first here would measure one model and run another — with a
    // separate judge model configured, auto-select would pick a mode for a model the judge never
    // sends a request to. The session model is the fallback, exactly as in the spawn.
    let model = jack_config::first_set(&get, jack_config::JUDGE_MODEL_KEYS)
        .or_else(|| jack_config::first_set(&get, jack_config::MODEL_KEYS))
        .unwrap_or_default();
    let provision = classify_provision(&url, &model);
    let probe = index(provision, &url, &model);
    choose_provider(provision, probe.as_deref())
}

/// A cached [`crate::hunch_probe::ProbeResult`] projected onto [`ProviderProbe`] — the last link in
/// #562's chain: measure once, cache, then let the decision table read the measurement.
///
/// This is an **adapter, not a policy**: every accessor returns the measured fact verbatim, and the
/// only thing derived here is [`ProviderProbe::chat_url_shape`], which the probe reports as a
/// resolved URL rather than an enum. Deriving it from the URL the probe returned (rather than from
/// the provision) keeps the probe's own answer authoritative — a self-hosted box behind a proxy
/// that really does use `:generateContent` is described by what it said, not by its hostname.
///
/// It lives here, not in `hunch_probe`, because the dependency runs one way: `hunch_probe` is
/// forbidden `judge_provider` (its module docs say so), while the decision table may read a probe.
#[derive(Debug, Clone)]
pub struct Measured {
    result: crate::hunch_probe::ProbeResult,
    model: String,
}

impl Measured {
    /// Wrap a measured result. `model` is used only to shape a non-`/v1` chat URL.
    #[must_use]
    pub fn new(result: crate::hunch_probe::ProbeResult, model: impl Into<String>) -> Self {
        Self {
            result,
            model: model.into(),
        }
    }
}

impl ProviderProbe for Measured {
    fn logprobs(&self) -> bool {
        self.result.logprobs
    }
    fn constraint_honoured(&self) -> bool {
        self.result.constraint_honoured
    }
    fn thinks_only(&self) -> bool {
        self.result.thinks_only
    }
    fn max_top_logprobs(&self) -> Option<u8> {
        self.result.max_top_logprobs
    }
    fn chat_url_shape(&self) -> ChatUrlShape {
        match self.result.chat_url.as_deref() {
            Some(url) if url.contains(":generateContent") => ChatUrlShape::GeminiGenerateContent,
            Some(url) if url.contains("/openai/deployments/") => ChatUrlShape::AzureDeployment,
            _ => ChatUrlShape::OpenAiCompatible,
        }
    }
    fn model(&self) -> &str {
        &self.model
    }
    fn mode_name(&self) -> Option<&str> {
        self.result.mode()
    }
    fn is_unsupported(&self) -> bool {
        self.result.is_unsupported()
    }
}

/// The probe cache's lookup shape: a boxed closure so it can live in a `OnceLock`.
///
/// It is **not** a bare `fn` pointer because the lookup has to capture the cache root and the
/// installed Hunch version — both are per-process state, and a `fn` pointer can capture neither.
/// The trait object is `Send + Sync` so the `OnceLock` remains usable from any thread.
pub type ProbeIndex =
    Box<dyn Fn(Provision, &str, &str) -> Option<Box<dyn ProviderProbe>> + Send + Sync>;

/// Where the probe cache **registers** itself.
///
/// The cache is owned by a parallel worker. It calls this once at startup (its own module, its own
/// file — neither side edits the other) and this module then consults it from
/// [`provider_choice_from_env`]. Registration after the first resolution would be too late, so a
/// second call returns `false` rather than pretending it took effect.
static PROBE_INDEX: std::sync::OnceLock<ProbeIndex> = std::sync::OnceLock::new();

/// Register the probe cache's lookup (see [`PROBE_INDEX`]). `false` when a lookup is already
/// registered — the first registration wins, and the caller can report that honestly.
pub fn register_probe_index(index: ProbeIndex) -> bool {
    PROBE_INDEX.set(index).is_ok()
}

/// Register a [`crate::hunch_probe::ProbeCache`] as the source of measurements, so a cached probe
/// result reaches the decision table.
///
/// This is the call the transport makes once, at construction, when the flag is on. It closes the
/// chain the earlier commits left open: without it `PROBE_INDEX` is empty, `provider_choice_from_env`
/// resolves `Unmeasured` forever, and flag-on selects nothing at all — a mode decision never
/// reached because no measurement was ever offered to it.
///
/// `hunch_version` is part of the cache key, so it must be the version of the child actually
/// installed. `None` is its own bucket (see [`crate::hunch_probe::ProbeKey`]): an unknown version
/// must not be conflated with a specific one. The lookup is read-only — it never spawns, never
/// writes, and never blocks, because the spawn belongs to the probe step, not to a mode decision.
///
/// Returns `false` when a lookup is already registered, matching [`register_probe_index`].
pub fn register_probe_cache(
    cache: crate::hunch_probe::ProbeCache,
    hunch_version: Option<String>,
) -> bool {
    register_probe_index(Box::new(move |_provision, url, model| {
        let key = crate::hunch_probe::ProbeKey::new(url, model, hunch_version.clone());
        cache
            .get(&key)
            .map(|result| Box::new(Measured::new(result, model)) as Box<dyn ProviderProbe>)
    }))
}

/// The selection for the **current** process environment, consulting the registered probe cache
/// when there is one. `Disabled` unless `JACK_JUDGE_PROVIDER_AUTO` says otherwise.
#[must_use]
pub fn provider_choice_from_env() -> ProviderChoice {
    provider_choice(
        |key| std::env::var(key).ok(),
        |provision, url, model| match PROBE_INDEX.get() {
            Some(index) => index(provision, url, model),
            None => None,
        },
    )
}

/// The selection from an explicit environment getter and the registered probe cache — the seam a
/// test uses without touching the process environment.
#[must_use]
pub fn provider_choice_with(get: impl Fn(&str) -> Option<String>) -> ProviderChoice {
    provider_choice(get, |provision, url, model| match PROBE_INDEX.get() {
        Some(index) => index(provision, url, model),
        None => None,
    })
}

/// **The admission gate** — how the hosted-backend concurrency bound is *consumed* (#562 point 4).
///
/// The transport is deliberately serialized on one child ([`crate::judge_child::LibraryTransport`]
/// holds one mutex, one request in flight), so "concurrency" here is not parallelism: it is the
/// number of callers allowed to be **admitted and waiting** for that one child. Without a bound, a
/// burst of judge sites queues without limit — which is exactly the request pile-up #514 names
/// (`stdin` pipe fill, then a wedged child).
///
/// A caller that cannot be admitted within its own judgement budget is refused, and the refusal is
/// visible: it is the transport's `[hunch]` line naming the limit. Refusing is the right failure —
/// the judge is fail-open, so a refused call is a quiet no-op rather than a pile-up.
pub struct AdmissionGate {
    limit: usize,
    admitted: std::sync::Mutex<usize>,
    released: std::sync::Condvar,
}

/// One admission. Dropping it releases the slot, so no path can leak one.
pub struct AdmissionSlot<'a>(&'a AdmissionGate);

impl AdmissionGate {
    /// A gate admitting at most `limit` callers at once. `0` means unbounded.
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            admitted: std::sync::Mutex::new(0),
            released: std::sync::Condvar::new(),
        }
    }

    /// The bound this gate enforces (`0` = unbounded).
    #[must_use]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Admits one caller, waiting at most `wait_ms` for a slot. `None` means the bound was not
    /// obtained in time — the caller reports it and fails open.
    ///
    /// A poisoned lock is recovered, never unwrapped: the gate is on the diagnostic/refusal path
    /// and must not be able to panic a turn.
    #[must_use]
    pub fn acquire(&self, wait_ms: u64) -> Option<AdmissionSlot<'_>> {
        if self.limit == 0 {
            return Some(AdmissionSlot(self));
        }
        let mut admitted = self
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        loop {
            if *admitted < self.limit {
                *admitted += 1;
                return Some(AdmissionSlot(self));
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return None;
            }
            admitted = self
                .released
                .wait_timeout(admitted, left)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    /// Slots currently admitted (for tests and the debug line).
    #[must_use]
    pub fn in_flight(&self) -> usize {
        if self.limit == 0 {
            return 0;
        }
        *self
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn release(&self) {
        let mut admitted = self
            .admitted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *admitted = admitted.saturating_sub(1);
        drop(admitted);
        self.released.notify_one();
    }
}

impl Drop for AdmissionSlot<'_> {
    fn drop(&mut self) {
        self.0.release();
    }
}

impl std::fmt::Debug for AdmissionGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdmissionGate")
            .field("limit", &self.limit)
            .field("in_flight", &self.in_flight())
            .finish()
    }
}

impl std::fmt::Debug for AdmissionSlot<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdmissionSlot").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A base URL for the Messages API, built at runtime from the host constant the classifier
    /// matches on, so this file spells the hostname exactly once. Not a real endpoint: the
    /// classifier only reads the host and path shape.
    fn messages_api_base() -> String {
        format!("https://api.{MESSAGES_API_HOST}/v1")
    }

    /// A pure lookup over a fixed pair list, so an environment can be described without touching
    /// the process environment.
    fn env_from<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_string())
        }
    }

    /// A probe with every fact spelled out, so each table row is one literal.
    struct Facts {
        logprobs: bool,
        constraint_honoured: bool,
        thinks_only: bool,
        max_top_logprobs: Option<u8>,
        shape: ChatUrlShape,
        sample_supported: bool,
        base: &'static str,
        model: &'static str,
    }

    impl Default for Facts {
        fn default() -> Self {
            Self {
                logprobs: true,
                constraint_honoured: true,
                thinks_only: false,
                max_top_logprobs: None,
                shape: ChatUrlShape::OpenAiCompatible,
                sample_supported: true,
                base: "http://127.0.0.1:8100",
                model: "local-model",
            }
        }
    }

    impl ProviderProbe for Facts {
        fn logprobs(&self) -> bool {
            self.logprobs
        }
        fn constraint_honoured(&self) -> bool {
            self.constraint_honoured
        }
        fn thinks_only(&self) -> bool {
            self.thinks_only
        }
        fn max_top_logprobs(&self) -> Option<u8> {
            self.max_top_logprobs
        }
        fn chat_url_shape(&self) -> ChatUrlShape {
            self.shape
        }
        fn sample_supported(&self) -> bool {
            self.sample_supported
        }
        fn base_url(&self) -> &str {
            self.base
        }
        fn model(&self) -> &str {
            self.model
        }
    }

    // ---------------------------------------------------------------- classification

    #[test]
    fn classify_covers_every_provider_class_by_host_and_path_shape() {
        let messages_api = messages_api_base();
        let cases: &[(&str, &str, Provision)] = &[
            (
                "https://openrouter.ai/api/v1",
                "google/gemma-4-31b",
                Provision::OpenRouter,
            ),
            (
                messages_api.as_str(),
                "a-model-on-the-messages-api",
                Provision::MessagesApi,
            ),
            ("https://api.openai.com/v1", "gpt-4.1", Provision::OpenAi),
            (
                "https://api.openai.com/v1",
                "o3-mini",
                Provision::OpenAiReasoning,
            ),
            (
                "https://api.openai.com/v1",
                "openai/gpt-5",
                Provision::OpenAiReasoning,
            ),
            (
                "https://generativelanguage.googleapis.com",
                "gemini-3-pro",
                Provision::Gemini,
            ),
            (
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro",
                "gemini-3-pro",
                Provision::Gemini,
            ),
            (
                "https://jack.openai.azure.com",
                "gpt-4.1",
                Provision::Azure,
            ),
            (
                "https://gateway.example.com/openai/deployments/jack/chat/completions?api-version=2024-10-21",
                "gpt-4.1",
                Provision::Azure,
            ),
            (
                "https://api.together.ai/v1",
                "qwen3-coder",
                Provision::Together,
            ),
            (
                "https://api.fireworks.ai/inference/v1",
                "llama-4",
                Provision::Fireworks,
            ),
            // A local vLLM: the only class where `deliberate` is legal.
            ("http://127.0.0.1:8000/v1", "mistral-small", Provision::SelfHosted),
            ("http://vllm.internal:8000", "any", Provision::SelfHosted),
        ];
        for (url, model, want) in cases {
            assert_eq!(
                classify_provision(url, model),
                *want,
                "url={url} model={model}"
            );
        }
    }

    /// Azure's host is `*.openai.azure.com`, so an `openai` host check that ran first would
    /// classify every deployment as OpenAI direct — and then send `max_tokens` where Azure's
    /// reasoning deployments need `max_completion_tokens`.
    #[test]
    fn classify_puts_azure_ahead_of_the_openai_host_rule() {
        assert_eq!(
            classify_provision("https://jack.openai.azure.com", "o3-mini"),
            Provision::Azure,
            "an Azure reasoning deployment is AZURE's URL shape, not the OpenAI class"
        );
        // A lookalike host is not OpenAI: the suffix match is on a label boundary.
        assert_eq!(
            classify_provision("https://notopenai.com/v1", "gpt-4.1"),
            Provision::SelfHosted
        );
        // Ports, userinfo and IPv6 literals never become part of the host label.
        assert_eq!(
            classify_provision("https://user:pw@api.openai.com:443/v1", "gpt-4.1"),
            Provision::OpenAi
        );
        assert_eq!(
            classify_provision("http://[::1]:8000/v1", "any"),
            Provision::SelfHosted
        );
    }

    // ---------------------------------------------------------------- decision table

    /// Row (a): the constraint binds and logprobs arrive — the best mode, unmodified.
    #[test]
    fn row_a_constraint_honoured_with_logprobs_is_one_token_constrained() {
        let decision = choose_mode(Provision::SelfHosted, &Facts::default());
        let JudgeDecision::Run {
            mode, constrained, ..
        } = decision
        else {
            panic!("row (a) must run Hunch");
        };
        assert_eq!(mode, HunchMode::OneToken);
        assert!(
            constrained,
            "the constraint bound, so constrained stays true"
        );
        assert!(
            env_fragments(&decision).is_empty(),
            "row (a) adds no fragment: nothing about it differs from Hunch's default"
        );
    }

    /// Row (b): thinks-only on a self-hosted endpoint — `deliberate`.
    #[test]
    fn row_b_thinks_only_is_deliberate_on_self_hosted() {
        let facts = Facts {
            logprobs: false,
            constraint_honoured: false,
            thinks_only: true,
            ..Facts::default()
        };
        let decision = choose_mode(Provision::SelfHosted, &facts);
        assert_eq!(decision.mode(), Some(HunchMode::Deliberate));
        // A hosted thinks-only model cannot deliberate, so it falls through to the logprob rows —
        // and with no logprobs that is `sample`, not a paid unconstrained pass.
        assert_eq!(
            choose_mode(Provision::MessagesApi, &facts).mode(),
            Some(HunchMode::Sample),
            "deliberate is self-hosted only"
        );
    }

    /// Row (c): the constraint was ignored BUT logprobs arrive — `one_token` with
    /// `constrained=false`. This is the OpenRouter open-model case measured at 98.8% / 99.6%, so it
    /// must not fall back to `sample`.
    #[test]
    fn row_c_constraint_ignored_with_logprobs_is_one_token_unconstrained() {
        let facts = Facts {
            logprobs: true,
            constraint_honoured: false,
            ..Facts::default()
        };
        let decision = choose_mode(Provision::OpenRouter, &facts);
        let JudgeDecision::Run {
            mode,
            constrained,
            extra_body,
            ..
        } = &decision
        else {
            panic!("row (c) must run Hunch");
        };
        assert_eq!(
            *mode,
            HunchMode::OneToken,
            "not sample: the logprobs are real"
        );
        assert!(
            !constrained,
            "row (c) is exactly the unconstrained one_token"
        );
        assert_eq!(
            extra_body,
            &json!({"provider": {"require_parameters": true}, "reasoning": {"enabled": false}}),
            "OpenRouter needs both fields, exactly"
        );
        assert_eq!(
            env_fragments(&decision),
            vec![
                (HUNCH_CONSTRAINED_ENV, "false".to_string()),
                (
                    HUNCH_EXTRA_BODY_ENV,
                    r#"{"provider":{"require_parameters":true},"reasoning":{"enabled":false}}"#
                        .to_string()
                ),
            ],
            "the fragments are the seam values Hunch v2.3.0 reads"
        );
    }

    /// Row (d): no logprobs, but the sample path works — `sample`, and nothing else.
    #[test]
    fn row_d_no_logprobs_is_sample() {
        let facts = Facts {
            logprobs: false,
            constraint_honoured: false,
            sample_supported: true,
            ..Facts::default()
        };
        let decision = choose_mode(Provision::MessagesApi, &facts);
        assert_eq!(decision.mode(), Some(HunchMode::Sample));
        assert_eq!(
            env_fragments(&decision),
            vec![(HUNCH_CONSTRAINED_ENV, "false".to_string())],
            "sample does not constrain, so the flag is explicit"
        );
    }

    /// Row (e): no logprobs and no sample path — Hunch is OFF, and the reason says why. Never
    /// silent: the reason names the class, both missing facts, and what to do about it.
    #[test]
    fn row_e_no_logprobs_and_no_sample_turns_hunch_off_visibly() {
        let facts = Facts {
            logprobs: false,
            constraint_honoured: false,
            sample_supported: false,
            ..Facts::default()
        };
        let decision = choose_mode(Provision::MessagesApi, &facts);
        let JudgeDecision::Off { reason } = &decision else {
            panic!("row (e) must turn Hunch off");
        };
        let text = reason.as_str();
        assert!(text.contains("messages-api"), "the class is named: {text}");
        assert!(
            text.contains("logprobs=no"),
            "the missing fact is named: {text}"
        );
        assert!(
            text.contains("sample=unavailable"),
            "the second missing fact is named: {text}"
        );
        assert!(
            text.contains("JACK_JUDGE_MODEL"),
            "an off judge must say what to do: {text}"
        );
        assert!(
            env_fragments(&decision).is_empty(),
            "an off decision injects nothing"
        );

        // The post-hoc entry into row (e): a sample run that failed.
        let late = off_after_sample_failure("400 `logprobs` unsupported");
        assert!(
            late.off_reason()
                .is_some_and(|reason| reason.as_str().contains("400 `logprobs` unsupported")),
            "the observed cause is carried into the reason, not replaced"
        );
    }

    /// The whole table in one place, so a row cannot be edited without the others being restated.
    #[test]
    fn the_decision_table_holds_as_a_whole() {
        let rows: &[(bool, bool, bool, Provision, Option<HunchMode>)] = &[
            // constraint_honoured, logprobs, thinks_only, provision, expected mode
            (
                true,
                true,
                false,
                Provision::SelfHosted,
                Some(HunchMode::OneToken),
            ),
            (
                false,
                false,
                true,
                Provision::SelfHosted,
                Some(HunchMode::Deliberate),
            ),
            (
                false,
                true,
                false,
                Provision::OpenRouter,
                Some(HunchMode::OneToken),
            ),
            (
                false,
                false,
                false,
                Provision::MessagesApi,
                Some(HunchMode::Sample),
            ),
            (
                false,
                false,
                true,
                Provision::OpenRouter,
                Some(HunchMode::Sample),
            ),
        ];
        for (honoured, logprobs, thinks_only, provision, want) in rows {
            let facts = Facts {
                constraint_honoured: *honoured,
                logprobs: *logprobs,
                thinks_only: *thinks_only,
                sample_supported: true,
                ..Facts::default()
            };
            assert_eq!(
                choose_mode(*provision, &facts).mode(),
                *want,
                "honoured={honoured} logprobs={logprobs} thinks_only={thinks_only} \
                 provision={}",
                provision.as_str()
            );
        }
    }

    // ---------------------------------------------------------------- fragments

    /// #679 lever 1: the measured off-switch is `chat_template_kwargs.enable_thinking=false`, on
    /// every chat-completions-shaped provision — including the self-hosted box where the reporter's
    /// reasoning judge lives.
    #[test]
    fn thinking_off_is_sent_on_every_chat_shape() {
        for provision in [
            Provision::SelfHosted,
            Provision::OpenAi,
            Provision::OpenAiReasoning,
            Provision::Azure,
            Provision::Together,
            Provision::Fireworks,
            Provision::OpenRouter,
        ] {
            assert_eq!(
                thinking_off_body(provision),
                json!({ "chat_template_kwargs": { "enable_thinking": false } }),
                "{} must carry the off-switch",
                provision.as_str()
            );
        }
        // A wire with no chat template gets nothing invented: the budget fallback is its only lever.
        for provision in [Provision::Gemini, Provision::MessagesApi] {
            assert_eq!(
                thinking_off_body(provision),
                json!({}),
                "{} has no chat template to switch",
                provision.as_str()
            );
        }
    }

    /// #802: the gate is "known to reason", from EITHER source — a probe that measured `thinks_only`
    /// or a model name on the allowlist. An unnamed model on a class that does not reason is not
    /// known, which is what keeps the fallback from touching every backend.
    #[test]
    fn only_a_backend_known_to_reason_gets_the_off_switch() {
        // The probe's own measurement is enough, whatever the model is called.
        let thinks = Facts {
            thinks_only: true,
            ..Facts::default()
        };
        assert!(backend_is_known_to_reason(
            Provision::SelfHosted,
            "local-model",
            Some(&thinks)
        ));
        // The allowlist is enough with no probe at all (the flag-off path never probes).
        for model in [
            "Qwen/Qwen3.6-35B-A3B",
            "qwen3-coder",
            // Qwen4 is the family that walked past a `qwen3` prefix and went judge-dead (#802).
            "Qwen4-35B-A3B-uncensored",
            "qwen4-32b",
            // The family rule is the family, not a spelling of one major: a dash, a router
            // prefix and a later major all still match.
            "Qwen-4-72B",
            "qwen/qwen4-35b-a3b-uncensored",
            "qwen5-preview",
            "qwq-32b",
            "deepseek-r1",
            "magistral-small",
            "gpt-oss-120b",
            "glm-z1",
            "kimi-k2-thinking",
        ] {
            assert!(
                backend_is_known_to_reason(Provision::SelfHosted, model, None),
                "{model} is a thinking family"
            );
        }
        // An OpenAI reasoning class was itself decided by its name, so it needs no second reading.
        assert!(backend_is_known_to_reason(
            Provision::OpenAiReasoning,
            "",
            None
        ));
        // …and the same NAME is a reasoning model behind a router too, where the class is
        // `OpenRouter`/`Azure`/`Together` rather than `OpenAiReasoning` — the reporter's case.
        for (provision, model) in [
            (Provision::OpenRouter, "openai/o3-mini"),
            (Provision::Azure, "gpt-5"),
            (Provision::Together, "gpt-6-preview"),
            (Provision::OpenAi, "o4-mini"),
            // A family list that has to survive a router's prefix on it.
            (Provision::OpenRouter, "qwen/qwen3-235b"),
        ] {
            assert!(
                backend_is_known_to_reason(provision, model, None),
                "{model} reasons on {provision:?} as well"
            );
        }
        // And an ordinary local model on an ordinary box is NOT known to reason.
        //
        // The Qwen rows are the version floor doing its work: `gte-Qwen2` is an embedder that
        // never answers a verdict, `qwen2.5` predates the thinking template, and a bare `qwen`
        // with no major to read is not a claim we can make.
        for model in [
            "llama-3.3-70b",
            "gemma-4-31b",
            "mistral-large",
            "",
            "gte-Qwen2-1.5B-instruct",
            "qwen2.5-72b-instruct",
            "qwen",
        ] {
            assert!(
                !backend_is_known_to_reason(Provision::SelfHosted, model, None),
                "{model:?} is not a known reasoning family"
            );
        }
        // A measured probe that says it does NOT think only overrides nothing the name does not say.
        let plain = Facts::default();
        assert!(!backend_is_known_to_reason(
            Provision::SelfHosted,
            "llama-3.3-70b",
            Some(&plain)
        ));
    }

    /// #802: with the flag off there is no plan, but the off-switch still reaches a reasoning
    /// backend — that is the whole defect this closes.
    #[test]
    fn the_flag_off_fallback_reaches_a_reasoning_backend() {
        let fragment = thinking_off_fragment_from_env(
            env_from(&[
                ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
                ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
            ]),
            None,
        )
        .expect("a reasoning backend gets the off-switch without the flag");
        assert_eq!(fragment.0, HUNCH_EXTRA_BODY_ENV);
        assert_eq!(
            fragment.1, r#"{"chat_template_kwargs":{"enable_thinking":false}}"#,
            "the measured off-switch, exactly"
        );
        // The session model is the fallback the spawn itself uses, so it gates too.
        assert!(
            thinking_off_fragment_from_env(
                env_from(&[
                    ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
                    ("JACK_MODEL", "Qwen/Qwen3.6-35B-A3B"),
                ]),
                None
            )
            .is_some(),
            "JACK_MODEL names the same model when no judge model is set"
        );
        // No backend at all, or a name and endpoint that do not reason: nothing.
        assert_eq!(
            thinking_off_fragment_from_env(
                env_from(&[("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B")]),
                None
            ),
            None,
            "no URL means no class to be sure of"
        );
        assert_eq!(
            thinking_off_fragment_from_env(
                env_from(&[
                    ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
                    ("JACK_JUDGE_MODEL", "llama-3.3-70b"),
                ]),
                None
            ),
            None,
            "an ordinary local model is not known to reason"
        );
    }

    /// #679/#802: the shapes with no chat template stay inert even on a thinking model — Gemini and
    /// the Messages API carry an empty body, so sending one would be a field they reject.
    #[test]
    fn the_flag_off_fallback_is_inert_for_shapes_without_a_chat_template() {
        for base in [
            "https://generativelanguage.googleapis.com/v1beta",
            "https://api.anthropic.com/v1",
        ] {
            assert_eq!(
                thinking_off_fragment_from_env(
                    env_from(&[
                        ("JACK_BASE_URL", base),
                        ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
                    ]),
                    None
                ),
                None,
                "{base} has no chat template to switch"
            );
        }
    }

    /// #679: an `HUNCH_EXTRA_BODY` the deployment already set is never overwritten — two values for
    /// one env key is a latent bug, and the operator's value is the deliberate one.
    #[test]
    fn a_set_extra_body_wins_over_the_fallback() {
        assert_eq!(
            thinking_off_fragment_from_env(
                env_from(&[
                    ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
                    ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
                    ("HUNCH_EXTRA_BODY", r#"{"top_k":5}"#),
                ]),
                None
            ),
            None
        );
        // A blank one is not a value, so the fallback still applies.
        assert!(thinking_off_fragment_from_env(
            env_from(&[
                ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
                ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
                ("HUNCH_EXTRA_BODY", "  "),
            ]),
            None
        )
        .is_some());
    }

    /// The same bail-out at the plan level: OpenRouter's table-set `reasoning.enabled=false` body
    /// survives untouched even though OpenRouter is a chat shape.
    #[test]
    fn a_table_set_extra_body_survives_a_reasoning_model() {
        let facts = Facts {
            model: "Qwen/Qwen3.6-35B-A3B",
            ..Facts::default()
        };
        let plan = plan_for(Provision::OpenRouter, &facts).expect("a measured probe plans");
        let bodies: Vec<&String> = plan
            .env
            .iter()
            .filter(|(key, _)| *key == HUNCH_EXTRA_BODY_ENV)
            .map(|(_, value)| value)
            .collect();
        assert_eq!(
            bodies,
            vec![
                &r#"{"provider":{"require_parameters":true},"reasoning":{"enabled":false}}"#
                    .to_string()
            ],
            "exactly one body, the table's own — never merged"
        );
    }

    /// #802: the plan path (#679) is **not** gated on the allowlist. It already has a measurement
    /// and only runs with the flag on, so a flag-on session whose model the allowlist does not name
    /// must still get the switch — gating it here would drop it from exactly those sessions.
    #[test]
    fn a_planned_non_allowlisted_model_still_gets_the_off_switch() {
        // `SelfHosted` carries no table body of its own, so an `HUNCH_EXTRA_BODY` can only come
        // from the thinking-off fragment.
        let facts = Facts {
            model: "llama-3.3-70b",
            ..Facts::default()
        };
        let plan = plan_for(Provision::SelfHosted, &facts).expect("a measured probe plans");
        let bodies: Vec<&String> = plan
            .env
            .iter()
            .filter(|(key, _)| *key == HUNCH_EXTRA_BODY_ENV)
            .map(|(_, value)| value)
            .collect();
        assert_eq!(
            bodies,
            vec![&r#"{"chat_template_kwargs":{"enable_thinking":false}}"#.to_string()],
            "the plan path keeps #679's unconditional switch: {:?}",
            plan.env
        );
        // …and a shape with no chat template is still inert on this path.
        let gemini = Facts {
            model: "llama-3.3-70b",
            ..Facts::default()
        };
        let plan = plan_for(Provision::Gemini, &gemini).expect("a measured Gemini probe plans");
        assert!(
            plan.env.iter().all(|(key, _)| *key != HUNCH_EXTRA_BODY_ENV),
            "Gemini carries no template kwargs: {:?}",
            plan.env
        );
    }

    /// #802: a deployment that names its backend Hunch-native sets `HUNCH_BACKEND_URL` and never
    /// `JACK_BASE_URL`. Gating on Jack's name alone would leave exactly that deployment unswitched,
    /// so the Hunch-native name is read first — the same precedence the spawn's #511 mapping has.
    #[test]
    fn a_hunch_native_backend_gates_on_its_own_url() {
        let fragment = thinking_off_fragment_from_env(
            env_from(&[
                ("HUNCH_BACKEND_URL", "http://127.0.0.1:8081/v1"),
                ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
            ]),
            None,
        )
        .expect("the Hunch-native name reaches the gate");
        assert_eq!(
            fragment.1,
            r#"{"chat_template_kwargs":{"enable_thinking":false}}"#
        );
        // An explicit Hunch URL wins over a Jack one, as it does in `inherited_backend_env`.
        assert_eq!(
            thinking_off_fragment_from_env(
                env_from(&[
                    (
                        "HUNCH_BACKEND_URL",
                        "https://generativelanguage.googleapis.com/v1beta"
                    ),
                    ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
                    ("JACK_JUDGE_MODEL", "Qwen/Qwen3.6-35B-A3B"),
                ]),
                None,
            ),
            None,
            "the explicit Hunch backend decides the shape, so Gemini stays inert"
        );
        // The caller's own model wins over every env name, because it is the one being spawned.
        assert!(
            thinking_off_fragment_from_env(
                env_from(&[
                    ("JACK_BASE_URL", "http://127.0.0.1:8081/v1"),
                    ("JACK_MODEL", "llama-3.3-70b"),
                ]),
                Some("Qwen/Qwen3.6-35B-A3B"),
            )
            .is_some(),
            "the spawn's model decides the gate, not a stale env name"
        );
    }

    /// #679 lever 2: the budget floor is large enough to survive a reasoning pass. The measurement:
    /// `max_tokens=20` on the reporter's judge returned `finish_reason=length` with `content=null`,
    /// while `max_tokens=400` returned a verdict. A sliver of tokens is not a cheap verdict on a
    /// thinking model — it is no verdict at all.
    /// The floor must clear the measured failure point. Written as a COMPILE-TIME assertion
    /// (`const` block) rather than a `#[test]` body: clippy's `assertions_on_constants` rejects a
    /// runtime `assert!` whose operands are both constants, and rightly so — the check belongs
    /// where it can never be skipped, at build time.
    const _: () = assert!(
        JUDGE_REASONING_BUDGET_TOKENS >= 400,
        "the floor must exceed the 20-token budget that produced an empty reply"
    );

    #[test]
    fn openai_reasoning_carries_max_completion_tokens_and_no_extra_body() {
        let decision = choose_mode(Provision::OpenAiReasoning, &Facts::default());
        let JudgeDecision::Run {
            token_limit,
            extra_body,
            ..
        } = &decision
        else {
            panic!("an OpenAI reasoning judge must run");
        };
        assert_eq!(*token_limit, TokenLimitField::MaxCompletionTokens);
        assert_eq!(token_limit.as_str(), "max_completion_tokens");
        assert_eq!(
            extra_body,
            &json!({}),
            "OpenAI direct needs no extra body field"
        );
        // Every other class keeps `max_tokens`.
        let other = choose_mode(Provision::SelfHosted, &Facts::default());
        assert_eq!(
            other,
            JudgeDecision::Run {
                mode: HunchMode::OneToken,
                constrained: true,
                extra_body: json!({}),
                max_top_logprobs: None,
                chat_url: None,
                token_limit: TokenLimitField::MaxTokens,
            },
            "a self-hosted one_token is exactly Hunch's default: no fragment at all"
        );
        assert_eq!(
            TokenLimitField::from(Provision::OpenAiReasoning),
            TokenLimitField::MaxCompletionTokens
        );
    }

    #[test]
    fn together_and_fireworks_clamp_top_logprobs_to_five() {
        let facts = Facts {
            max_top_logprobs: Some(20),
            ..Facts::default()
        };
        for provision in [Provision::Together, Provision::Fireworks] {
            let decision = choose_mode(provision, &facts);
            let JudgeDecision::Run {
                max_top_logprobs, ..
            } = &decision
            else {
                panic!("the judge must run");
            };
            assert_eq!(*max_top_logprobs, Some(5), "{}", provision.as_str());
            assert_eq!(
                env_fragments(&decision),
                vec![(HUNCH_MAX_TOP_LOGPROPS_ENV, "5".to_string())]
            );
        }
        // A provider with no cap keeps the measured value; a value below the cap is untouched.
        assert_eq!(
            max_top_logprobs_for(Provision::OpenRouter, Some(20)),
            Some(20)
        );
        assert_eq!(max_top_logprobs_for(Provision::Together, Some(3)), Some(3));
        assert_eq!(max_top_logprobs_for(Provision::Together, None), None);
    }

    #[test]
    fn gemini_and_azure_get_a_shaped_chat_url() {
        assert_eq!(
            chat_url_for(
                ChatUrlShape::GeminiGenerateContent,
                "https://generativelanguage.googleapis.com/v1beta",
                "gemini-3-pro",
            )
            .as_deref(),
            Some(
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro:generateContent"
            )
        );
        assert_eq!(
            chat_url_for(
                ChatUrlShape::AzureDeployment,
                "https://jack.openai.azure.com",
                "gpt-4.1",
            )
            .as_deref(),
            Some(
                "https://jack.openai.azure.com/openai/deployments/gpt-4.1/chat/completions\
                 ?api-version=2024-10-21"
            )
        );
        // A base that already names its deployment keeps it, and its api-version, rather than
        // silently re-deriving both from the model name.
        assert_eq!(
            chat_url_for(
                ChatUrlShape::AzureDeployment,
                "https://jack.openai.azure.com/openai/deployments/prod?api-version=2025-01-01",
                "gpt-4.1",
            )
            .as_deref(),
            Some(
                "https://jack.openai.azure.com/openai/deployments/prod/chat/completions\
                 ?api-version=2025-01-01"
            )
        );
        // The OpenAI-compatible default is not shaped at all: Hunch already builds it.
        assert_eq!(
            chat_url_for(
                ChatUrlShape::OpenAiCompatible,
                "http://127.0.0.1:8000/v1",
                "m"
            ),
            None
        );
        // No base, or no model for a shape that needs one, is `None` — never a half URL.
        assert_eq!(
            chat_url_for(ChatUrlShape::GeminiGenerateContent, "", "m"),
            None
        );
        assert_eq!(
            chat_url_for(ChatUrlShape::GeminiGenerateContent, "https://g", ""),
            None
        );
        assert_eq!(
            chat_url_for(
                ChatUrlShape::AzureDeployment,
                "https://a.openai.azure.com",
                ""
            ),
            None
        );
    }

    /// The shaped URL reaches the fragment list with the model the probe carries.
    #[test]
    fn a_shaped_provision_emits_hunch_chat_url() {
        let facts = Facts {
            shape: ChatUrlShape::GeminiGenerateContent,
            base: "https://generativelanguage.googleapis.com",
            model: "gemini-3-pro",
            ..Facts::default()
        };
        let decision = choose_mode(Provision::Gemini, &facts);
        assert_eq!(
            env_fragments(&decision),
            vec![(
                HUNCH_CHAT_URL_ENV,
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro:generateContent"
                    .to_string()
            )]
        );
    }

    // ---------------------------------------------------------------- plan + flag

    #[test]
    fn a_plan_carries_the_class_decision_fragments_and_the_concurrency_bound() {
        let plan = plan_for(
            Provision::OpenRouter,
            &Facts {
                constraint_honoured: false,
                ..Facts::default()
            },
        )
        .expect("a measured probe yields a plan");
        assert_eq!(plan.provision, Provision::OpenRouter);
        assert_eq!(plan.mode(), Some(HunchMode::OneToken));
        assert_eq!(
            plan.max_concurrency, DEFAULT_HOSTED_MAX_CONCURRENCY,
            "a hosted backend gets the ~4 admission bound"
        );
        assert!(
            plan.debug_line().contains("provider=openrouter")
                && plan.debug_line().contains("mode=one_token")
                && plan.debug_line().contains("constrained=false"),
            "one line says what was decided: {}",
            plan.debug_line()
        );

        // Self-hosted is admitted unbounded, and says so.
        let local = plan_for(Provision::SelfHosted, &Facts::default()).unwrap();
        assert_eq!(local.max_concurrency, 0);
    }

    /// Row (e) at the plan level: no plan at all, so the spawn turns the judge off with the reason.
    #[test]
    fn an_off_decision_yields_no_plan_but_a_visible_reason() {
        let decision = choose_mode(
            Provision::MessagesApi,
            &Facts {
                logprobs: false,
                sample_supported: false,
                ..Facts::default()
            },
        );
        let reason = decision
            .off_reason()
            .expect("row (e) is off")
            .as_str()
            .to_string();
        let plan = ActivePlan {
            provision: Provision::MessagesApi,
            decision,
            env: Vec::new(),
            max_concurrency: 4,
            mode_name: None,
        };
        assert!(plan.mode().is_none());
        assert!(
            plan.debug_line().contains("HUNCH OFF") && plan.debug_line().contains(&reason),
            "the off line carries the reason verbatim: {}",
            plan.debug_line()
        );
    }

    /// The flag is **default OFF** and only an explicit truthy value turns it on — the same rule
    /// `JACK_DYN_MEM_DEBUG` follows.
    #[test]
    fn the_flag_is_off_by_default_and_needs_an_explicit_truthy_value() {
        assert!(!provider_auto_enabled_from(|_| None), "absent ⇒ off");
        assert!(
            !provider_auto_enabled_from(|_| Some(String::new())),
            "empty ⇒ off"
        );
        for on in ["1", "true", "TRUE", " yes ", "on"] {
            assert!(
                provider_auto_enabled_from(|_| Some(on.into())),
                "{on:?} must turn the selection on"
            );
        }
        for off in ["0", "false", "no", "off", "maybe", "auto"] {
            assert!(
                !provider_auto_enabled_from(|_| Some(off.into())),
                "{off:?} must leave the spawn untouched"
            );
        }
    }

    /// Flag off ⇒ the spawn is untouched. Flag on with no backend URL, or with nothing measured,
    /// is likewise inert — a selection made from ignorance would pick `sample` and cost 7–50× per
    /// call.
    #[test]
    fn the_selection_is_off_without_the_flag_a_backend_or_a_measurement() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_string())
            }
        };
        // Flag off: a configured backend and a measured probe still yields nothing.
        assert_eq!(
            provider_choice(
                env(&[("JACK_BASE_URL", "https://openrouter.ai/api/v1")]),
                |_, _, _| Some(Box::new(Facts::default()))
            ),
            ProviderChoice::Disabled
        );
        // Flag on, no backend URL: nothing to classify.
        assert_eq!(
            provider_choice(env(&[("JACK_JUDGE_PROVIDER_AUTO", "1")]), |_, _, _| Some(
                Box::new(Facts::default())
            )),
            ProviderChoice::Unmeasured
        );
        // Flag on, backend present, but no measurement: no plan rather than a guessed mode.
        assert_eq!(
            provider_choice(
                env(&[
                    ("JACK_JUDGE_PROVIDER_AUTO", "1"),
                    ("JACK_BASE_URL", "https://openrouter.ai/api/v1"),
                ]),
                |_, _, _| None
            ),
            ProviderChoice::Unmeasured
        );
        assert!(
            ProviderChoice::Disabled.is_inert() && ProviderChoice::Unmeasured.is_inert(),
            "both inert states leave the spawn byte-identical"
        );
        // Flag on, backend present, probe measured: a plan, classified from the URL.
        let choice = provider_choice(
            env(&[
                ("JACK_JUDGE_PROVIDER_AUTO", "1"),
                ("JACK_BASE_URL", "https://openrouter.ai/api/v1"),
                ("JACK_MODEL", "google/gemma-4-31b"),
            ]),
            |_, _, _| {
                Some(Box::new(Facts {
                    constraint_honoured: false,
                    ..Facts::default()
                }))
            },
        );
        let plan = choice.plan().expect("a measured OpenRouter session plans");
        assert_eq!(plan.provision, Provision::OpenRouter);
        assert_eq!(plan.mode(), Some(HunchMode::OneToken));
        assert_eq!(choice.max_concurrency(), DEFAULT_HOSTED_MAX_CONCURRENCY);
        // The old entry point agrees with the richer one, so nothing can drift between them.
        assert_eq!(
            active_plan(
                env(&[
                    ("JACK_JUDGE_PROVIDER_AUTO", "1"),
                    ("JACK_BASE_URL", "https://openrouter.ai/api/v1"),
                    ("JACK_MODEL", "google/gemma-4-31b"),
                ]),
                |_, _, _| Some(Box::new(Facts {
                    constraint_honoured: false,
                    ..Facts::default()
                }))
            ),
            Some(plan.clone())
        );
    }

    /// Row (e) reaches the transport as a *state*, not as an absent plan: the spawn needs the
    /// reason to emit, and `Option` would have thrown it away.
    #[test]
    fn row_e_reaches_the_spawn_as_a_visible_off_state() {
        let get = |name: &str| match name {
            "JACK_JUDGE_PROVIDER_AUTO" => Some("on".to_string()),
            "JACK_BASE_URL" => Some(messages_api_base()),
            _ => None,
        };
        let choice = provider_choice(get, |_, _, _| {
            Some(Box::new(Facts {
                logprobs: false,
                constraint_honoured: false,
                sample_supported: false,
                ..Facts::default()
            }))
        });
        let reason = choice
            .off_reason()
            .expect("row (e) is off, not inert")
            .as_str();
        assert!(
            reason.contains("messages-api") && reason.contains("sample=unavailable"),
            "the off state carries why: {reason}"
        );
        assert!(!choice.is_inert(), "row (e) must change the spawn");
        assert_eq!(choice.max_concurrency(), 0);
    }

    /// The hosted-backend bound is **consumed**: at most N callers are admitted to wait for the one
    /// serialized child, and a caller that cannot be admitted in time is refused (the judge is
    /// fail-open, so a refusal is a quiet no-op instead of a request pile-up).
    #[test]
    fn the_admission_gate_bounds_hosted_callers_and_refuses_the_overflow() {
        let gate = AdmissionGate::new(2);
        let first = gate.acquire(0).expect("the first slot is free");
        let second = gate.acquire(0).expect("the second slot is free");
        assert_eq!(gate.in_flight(), 2);
        assert!(
            gate.acquire(1).is_none(),
            "the third caller must be refused, not queued without a bound"
        );
        drop(first);
        assert_eq!(gate.in_flight(), 1);
        assert!(
            gate.acquire(50).is_some(),
            "a released slot is taken by the next caller"
        );
        drop(second);

        // Zero is unbounded: a self-hosted endpoint's operator owns its own capacity plan.
        let unbounded = AdmissionGate::new(0);
        let slots: Vec<_> = (0..16)
            .map(|_| {
                unbounded
                    .acquire(0)
                    .expect("an unbounded gate never refuses")
            })
            .collect();
        assert_eq!(slots.len(), 16);
        assert_eq!(unbounded.in_flight(), 0, "unbounded tracks no slots");
        assert_eq!(gate.limit(), 2);
    }

    /// The unmeasured probe deliberately yields nothing: it must never be the source of a mode.
    #[test]
    fn the_unprobed_probe_never_selects_a_mode() {
        assert_eq!(choose_mode(Provision::SelfHosted, &Unprobed).mode(), None);
        assert_eq!(plan_for(Provision::OpenRouter, &Unprobed), None);
    }

    /// A stored probe result reaches the decision table through `Measured`.
    ///
    /// This is the link that was missing: the cache could store and the table could decide, but
    /// nothing joined them, so flag-on resolved `Unmeasured` and silently selected nothing. The
    /// assertion is on the **decision**, not just the adapter, so a future change that breaks the
    /// join (a key mismatch, a shape regression) fails here rather than in a live session.
    #[test]
    fn a_measured_result_reaches_the_decision_table() {
        let result = crate::hunch_probe::ProbeResult::new(
            true,  // logprobs
            false, // constraint not honoured
            false, // not think-only
            Some(5),
            None,
        );
        let measured = Measured::new(result, "gemma-3-27b");
        // logprobs + unconstrained + not-thinking on a self-hosted box is row (c): one_token.
        assert_eq!(
            choose_mode(Provision::SelfHosted, &measured).mode(),
            Some(HunchMode::OneToken)
        );
        // The same measurement on a provider that ignores the constraint still uses it.
        assert_eq!(
            choose_mode(Provision::OpenRouter, &measured).mode(),
            Some(HunchMode::OneToken)
        );
        // And the facts are passed through verbatim, not reinterpreted.
        assert_eq!(measured.max_top_logprobs(), Some(5));
        assert_eq!(measured.chat_url_shape(), ChatUrlShape::OpenAiCompatible);
    }

    /// The shape is derived from the URL the probe returned, not from the hostname, so a proxy
    /// fronting a Gemini-shaped endpoint is described by what it answered.
    #[test]
    fn a_measured_result_carries_its_own_url_shape() {
        let gemini = Measured::new(
            crate::hunch_probe::ProbeResult::new(
                false,
                false,
                false,
                None,
                Some("https://h/v1beta/models/m:generateContent".into()),
            ),
            "m",
        );
        assert_eq!(gemini.chat_url_shape(), ChatUrlShape::GeminiGenerateContent);

        let azure = Measured::new(
            crate::hunch_probe::ProbeResult::new(
                false,
                false,
                false,
                None,
                Some("https://h/openai/deployments/d/chat/completions".into()),
            ),
            "m",
        );
        assert_eq!(azure.chat_url_shape(), ChatUrlShape::AzureDeployment);

        let plain = Measured::new(
            crate::hunch_probe::ProbeResult::new(false, false, false, None, None),
            "m",
        );
        assert_eq!(plain.chat_url_shape(), ChatUrlShape::OpenAiCompatible);
    }

    /// The registered cache is what `provider_choice_with` consults — end to end, in this process.
    ///
    /// It runs in its own test binary process because `PROBE_INDEX` is a `OnceLock`: the first
    /// registration wins for the whole process, so this must not race another test that registers.
    #[test]
    fn a_registered_cache_feeds_the_environment_selection() {
        let dir = std::env::temp_dir().join(format!(
            "jack-562-probecache-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let cache =
            crate::hunch_probe::ProbeCache::new(dir.join(crate::hunch_probe::CACHE_DIR_NAME));
        let key = crate::hunch_probe::ProbeKey::new(
            "http://127.0.0.1:8000",
            "gemma-3-27b",
            Some("2.3.0".into()),
        );
        // A self-hosted measurement that makes row (c) reachable: logprobs, constraint ignored.
        let result = crate::hunch_probe::ProbeResult::new(true, false, false, Some(5), None);
        cache.store(&key, &result).expect("store the probe");

        assert!(
            register_probe_cache(cache, Some("2.3.0".into())),
            "the first registration in this process must succeed"
        );

        let choice = provider_choice_with(|k| match k {
            "JACK_JUDGE_PROVIDER_AUTO" => Some("1".to_string()),
            "JACK_BASE_URL" => Some("http://127.0.0.1:8000".to_string()),
            "JACK_MODEL" => Some("gemma-3-27b".to_string()),
            _ => None,
        });
        let ProviderChoice::Run(plan) = choice else {
            panic!("a stored measurement must select a plan, got {choice:?}");
        };
        assert_eq!(plan.decision.mode(), Some(HunchMode::OneToken));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
