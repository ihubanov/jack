//! The **judge client** (#221/#224) — the one place Jack asks a model for a *calibrated* yes/no.
//!
//! The judge turns a typed question into the probability that its answer is *yes*, read off a
//! model's constrained verdict token; the active-thread tier ([`crate::thread`]) is its first
//! caller, but the client is deliberately generic so the recall /
//! sufficiency checks share one call shape.
//!
//! # The wire contract
//!
//! One `POST <url>/v1/judge` carrying a shared `context` and a map of [`YesNoCheck`]s, answered by
//! `{ "results": { "<id>": { "p_yes": <0..1> } } }`. Hunch v2.1.0 keeps `p_yes` and adds the
//! uniform `answer` / `probability` / `reasoned` triple; the parser ([`parse_yes_no_results`])
//! reads either shape, remembering that `probability` is the confidence of the *answer*, not
//! P(yes). Checks over a shared context run in parallel on a cached prefix, so asking several
//! about one turn costs barely more than asking one — ask everything you might want in a single
//! call.
//!
//! # Fail-open, and why the shape is what it is
//!
//! Every failure — the service unreachable, a non-2xx, a timeout, or a shape we cannot read —
//! returns `None`, and every caller treats `None` as **don't act**. That is the fail-open floor the
//! tier depends on: with no judge, the tier is a quiet no-op, never an error on the turn path.
//! There is deliberately **no fallback** to a hand-rolled call shape: the judge talks to the same
//! gateway the session's own model uses, so "the judge is unreachable" almost always means "the
//! gateway is down", and a session whose model is down has nothing to fall back to anyway.
//!
//! Because a returned probability is only meaningful if the constraint actually bound, the client
//! also carries [`is_unsure`]: a read in the middle band is a shrug, and a caller that is about to
//! act *durably* on the verdict should spend more effort rather than treat the shrug as an answer.

use std::collections::BTreeMap;

use jack_config::{env_first_set, JUDGE_API_KEY_KEYS, JUDGE_MODEL_KEYS, JUDGE_URL_KEYS};
use serde_json::Value;

/// The judge service's **local** default, used when [`JUDGE_URL_KEYS`] is unset. The judge is a
/// per-machine service; a URL pointing at another host is somebody else's deployment.
pub const DEFAULT_JUDGE_URL: &str = "http://127.0.0.1:8791";

/// The env names selecting how the judge is reached (#224): **Jack's own** `JACK_JUDGE_MODE`, and
/// nothing else (#454). The companion name `HUNCH_MODE` is Hunch's own judging mode — a
/// `jack-local` deployment exports it for *its* Hunch use — so reading it here let an unrelated
/// export select
/// (and, with `library`, silently disable) Jack's judge: the #443 trap that resurfaced. A value
/// other than `library` (case-insensitive) resolves to [`JudgeMode::Http`] — the mode is fail-safe
/// to the path that is always available.
pub const JUDGE_MODE_KEYS: &[&str] = &["JACK_JUDGE_MODE"];

/// How the judge is reached (#224).
///
/// [`JudgeMode::Http`] is the type default and the fail-safe fallback: one `POST /v1/judge` to the
/// per-machine service. A shipped judge provision selects [`JudgeMode::Library`] instead. The
/// judge must not become a central service — it is **per instance** — so
/// [`JudgeMode::Library`] is the warm **in-process** mode: one judge child per session, spoken to
/// over JSON-RPC on stdin/stdout and kept warm — no daemon, no port, and it dies with the session.
///
/// **The trap, already paid for once (#224):** the library child must be spawned with a **managed
/// config file**, never env-only. Env-only configuration falls back to a low-accuracy single-token
/// mode *silently*, and the judge then looks like it is working while being much worse.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum JudgeMode {
    /// `POST <url>/v1/judge` — the per-machine service (the default).
    #[default]
    Http,
    /// A warm in-process judge child over stdio (#224): no daemon, no port, dies with the session.
    Library,
}

impl JudgeMode {
    /// The mode's wire/env spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            JudgeMode::Http => "http",
            JudgeMode::Library => "library",
        }
    }
}

/// Parse a [`JudgeMode`] from its env value. Only an explicit `library` (case-insensitive,
/// trimmed) selects the library mode; anything else — including a typo — is [`JudgeMode::Http`],
/// so an unreadable mode never silently disables the judge.
#[must_use]
fn parse_judge_mode(s: &str) -> JudgeMode {
    if s.trim().eq_ignore_ascii_case("library") {
        JudgeMode::Library
    } else {
        JudgeMode::Http
    }
}

/// Budget for one judgement, sized above the **tail** rather than the median. A slow judgement
/// costs the caller's latency, and a timeout fails *open* to `None` — which is indistinguishable
/// from "the judge said no" — so the call that lands in the tail is the one that must not be cut
/// short.
pub const DEFAULT_JUDGE_TIMEOUT_MS: u64 = 20_000;

/// Below this a read has committed to **no**; above [`UNSURE_HIGH`] it has committed to **yes**.
/// Between them the fast judge is hedging — see [`is_unsure`].
pub const UNSURE_LOW: f64 = 0.15;
/// See [`UNSURE_LOW`].
pub const UNSURE_HIGH: f64 = 0.85;

/// How hard the judge's model may think before it answers. On a reasoning model this — not the
/// model choice — is the accuracy dial: a low effort is fast and slightly flappy, a max effort is
/// seconds and stable. The client sends an effort only when a specific decision deserves it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    /// ~3 thinking tokens; the fastest, least stable read.
    Low,
    /// The per-turn default — bounded latency without leaving accuracy on the floor.
    High,
    /// For a *durable* verdict (one that edits state), where a handful of extra seconds is cheap.
    Max,
}

impl Effort {
    /// The wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::High => "high",
            Effort::Max => "max",
        }
    }
}

/// One yes/no check. `yes_if`/`no_if` are **not** decoration: naming the case that *looks* like yes
/// but is no is the highest-value thing a check does — a check without it read restatements as
/// replacements and cost almost every answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct YesNoCheck {
    /// The question, phrased so that a *yes* means "the thing the caller will act on".
    pub question: String,
    /// The case that is a **yes** (and, often, the near-miss that is not).
    pub yes_if: String,
    /// The case that is a **no** — especially the one that resembles a yes.
    pub no_if: String,
}

impl YesNoCheck {
    /// A check from its three fields.
    #[must_use]
    pub fn new(question: &str, yes_if: &str, no_if: &str) -> Self {
        Self {
            question: question.to_string(),
            yes_if: yes_if.to_string(),
            no_if: no_if.to_string(),
        }
    }
}

/// Where the judge lives and how to authenticate — resolved from Jack's own knobs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JudgeConfig {
    /// The service base URL ([`JUDGE_URL_KEYS`]), trailing slash trimmed; defaults to
    /// [`DEFAULT_JUDGE_URL`].
    pub url: String,
    /// The model override ([`JUDGE_MODEL_KEYS`]); `None` means the service's own default.
    pub model: Option<String>,
    /// The API key ([`JUDGE_API_KEY_KEYS`]); `None` sends no `authorization` header.
    pub api_key: Option<String>,
    /// How the judge is reached ([`JUDGE_MODE_KEYS`], #224); defaults to [`JudgeMode::Http`].
    pub mode: JudgeMode,
    /// Whether [`JudgeConfig::mode`] was **named** by the environment. When it was not, the
    /// transport may still select [`JudgeMode::Library`] if an installed child is present (#272):
    /// an install that ships `bin/jack-hunch` + `etc/jack/judge-managed.json` must use it without
    /// asking the user to export a knob. An explicit value always wins, including an explicit
    /// `http`.
    pub mode_explicit: bool,
    /// #679: whether a judge was **configured** for this run — i.e. some judge selector was named
    /// by the environment. `false` means [`JudgeConfig::url`] is only [`DEFAULT_JUDGE_URL`], the
    /// per-machine loopback default, and **no authority was ever named**: the gate still wants an
    /// answer, but a missing one is #649's case (a refusal, never a pass). The stop gate keys on
    /// this rather than on "a transport object exists", because one always does.
    pub configured: bool,
    /// #278: [`JudgeConfig::url`] is the session's **main route**, not a judge service. The operator
    /// ruling is that the stop axes reuse the model, auth and gateway the turn already uses, so no
    /// separate judge service has to exist; the local judge is an explicit opt-in, and the loopback
    /// default is only for a caller that armed no route at all.
    ///
    /// It also picks the **body shape**. A Hunch judge service takes the `{context, checks}` object;
    /// a gateway takes a Messages request and the verdict is forced out through a tool call. Sending
    /// the wrong one gets a 200 with no `results`, which reads as a broken judge rather than a
    /// mis-addressed one.
    pub main_route: bool,
}

/// Resolve the judge config through a caller-supplied key getter — the pure, testable core of
/// [`judge_config`] (same shape as [`jack_config::first_set`]). Unlike the embedding tier there is
/// **always** a config: the URL defaults to the service's loopback address.
#[must_use]
pub fn judge_config_with(get: impl Fn(&[&str]) -> Option<String>) -> JudgeConfig {
    // #838: the judge rides the **main route** when nothing judge-specific is named. The loopback
    // default is only correct on a machine that actually runs the service there; on an install whose
    // only reachable endpoint is the gateway, a loopback judge is unreachable and the verdicts that
    // were supposed to steer the fold never arrive. The base URL is the same endpoint the turn
    // itself uses, so riding it is the one guess that is not a guess.
    //
    // #278: **the main route by default.** The operator ruling is that the stop axes reuse the
    // model, auth and gateway the turn already uses, so no separate judge service has to exist, and
    // the local judge becomes an explicit opt-in (`JACK_JUDGE_URL` for the service, or
    // `JACK_JUDGE_MODE=library` for the child). Before this, an install with a gateway but no
    // `JACK_JUDGE_URL` sent every check to the loopback default, where nothing listens, and
    // collected a ~7 ms refusal per axis with no request ever on the wire (#278).
    //
    // The loopback default survives only for a caller that armed no route at all — and with no
    // route and no selector it stays unconfigured, so #649's "no judge is armed" still holds there.
    let trimmed = |v: Option<String>| {
        v.map(|u| u.trim().trim_end_matches('/').to_string())
            .filter(|u| !u.is_empty())
    };
    let judge_url = trimmed(get(JUDGE_URL_KEYS));
    let base_url = trimmed(get(jack_config::BASE_URL_KEYS));
    let mode_env = get(JUDGE_MODE_KEYS);
    let mode_explicit = mode_env.is_some();
    let mode = mode_env.map(|m| parse_judge_mode(&m)).unwrap_or_default();
    // Captured before `judge_url` is moved into `url` below, and read again by `configured`.
    let judge_named = judge_url.is_some();
    // A named judge service, or a named child, is the operator's explicit local choice — even when a
    // base URL is also set. Anything else that has a route rides it.
    let main_route = !judge_named && mode != JudgeMode::Library && base_url.is_some();
    let url = judge_url
        .or(base_url)
        .unwrap_or_else(|| DEFAULT_JUDGE_URL.to_string());
    let model = get(JUDGE_MODEL_KEYS)
        .filter(|m| !m.is_empty())
        // #838: same reasoning one level down — a judge with no model of its own answers as the
        // session's model, which is the model the session is already paying for.
        .or_else(|| get(jack_config::MODEL_KEYS).filter(|m| !m.is_empty()));
    let api_key = get(JUDGE_API_KEY_KEYS).filter(|k| !k.is_empty());
    // #278: on the main route the credential is the session's own — the gateway the turn already
    // authenticates to is the gateway being posted, so borrowing its key is the same reasoning as
    // borrowing the URL. A judge-specific key still wins.
    let api_key = if main_route {
        api_key.or_else(|| trimmed(get(jack_config::API_KEY_KEYS)))
    } else {
        api_key
    };
    // #679/#278: the gate wants an answer and keys "was a judge ARMED" on this. The main route
    // counts now — an operator who set a gateway and a model has an authority whether or not they
    // ever heard of the judge — so a missing verdict there is #679's conclude-and-hold, not #649's
    // "no judge is armed" refusal.
    //
    // A borrowed base URL with no model is still unconfigured: nothing told the gateway whom to
    // answer as, so that is a mis-addressed judge rather than an armed one.
    let configured = judge_named
        || mode_explicit
        || api_key.is_some()
        || (main_route && get(jack_config::MODEL_KEYS).is_some_and(|m| !m.trim().is_empty()));
    JudgeConfig {
        url,
        model,
        api_key,
        mode,
        mode_explicit,
        configured,
        main_route,
    }
}

/// Resolve the judge config from the process environment.
#[must_use]
pub fn judge_config() -> JudgeConfig {
    judge_config_with(env_first_set)
}

/// The wire object for one check: `{kind:"yesno", question, yes_if, no_if}`. Shared with the
/// library child transport (#224), whose `judge` params carry the same check shape.
pub(crate) fn check_value(c: &YesNoCheck) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("kind".into(), Value::String("yesno".to_string()));
    m.insert("question".into(), Value::String(c.question.clone()));
    m.insert("yes_if".into(), Value::String(c.yes_if.clone()));
    m.insert("no_if".into(), Value::String(c.no_if.clone()));
    Value::Object(m)
}

/// Build the `/v1/judge` request body — the pure, testable core of [`judge_yes_no`]. `model` and
/// `effort` are omitted when unset, so the service applies its own configured defaults.
#[must_use]
pub fn judge_request_body(
    context: &Value,
    checks: &BTreeMap<String, YesNoCheck>,
    model: Option<&str>,
    effort: Option<Effort>,
) -> Value {
    let mut check_map = serde_json::Map::new();
    for (id, c) in checks {
        check_map.insert(id.clone(), check_value(c));
    }
    let mut body = serde_json::Map::new();
    body.insert("context".into(), context.clone());
    if let Some(m) = model {
        body.insert("model".into(), Value::String(m.to_string()));
    }
    if let Some(e) = effort {
        body.insert("effort".into(), Value::String(e.as_str().to_string()));
    }
    body.insert("checks".into(), Value::Object(check_map));
    Value::Object(body)
}

/// The tool the main-route request forces the verdict through (#278).
///
/// A gateway has no `/v1/judge`, so the checks arrive as an ordinary Messages request and the answer
/// comes back as data rather than prose. One forced tool with a number per check is that: exactly one
/// entry per id, no parsing of sentences, and a model that writes "yes" in words cannot be mistaken
/// for 0.9.
pub const MAIN_ROUTE_TOOL: &str = "answer_checks";

/// The Messages path the main route is posted to (#278) — the turn's own endpoint, not a judge one.
pub const MAIN_ROUTE_PATH: &str = "/v1/messages";

/// #278: the `/v1/messages` body that asks the main route the same checks.
///
/// Deliberately **not** [`judge_request_body`]: a judge service is told about checks in its own
/// `{context, checks}` vocabulary, and a gateway answers a 200 to that shape with no `results` —
/// the "judge looks configured and broken" failure. The verdict is forced with `tool_choice`, so the
/// reply carries it in a `tool_use` block whatever the model's prose habits are.
#[must_use]
pub fn main_route_request_body(
    context: &Value,
    checks: &BTreeMap<String, YesNoCheck>,
    model: Option<&str>,
) -> Value {
    let mut props = serde_json::Map::new();
    let mut required = Vec::new();
    for (id, c) in checks {
        props.insert(
            id.clone(),
            serde_json::json!({
                "type": "number",
                "description": format!("P(yes) in 0..=1. {} Otherwise: {}", c.question, c.no_if),
                "minimum": 0.0,
                "maximum": 1.0,
            }),
        );
        required.push(Value::String(id.clone()));
    }
    let mut answers = serde_json::Map::new();
    answers.insert("type".into(), Value::String("object".into()));
    answers.insert("properties".into(), Value::Object(props));
    answers.insert("required".into(), Value::Array(required));

    let instruction = checks
        .iter()
        .map(|(id, c)| {
            format!(
                "- {id}: {} (yes if: {}; no if: {})",
                c.question, c.yes_if, c.no_if
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = format!(
        "Judge the run below by answering every check with a probability in 0..=1.\n\n{instruction}\n\n\
         Context:\n{}",
        context
    );

    serde_json::json!({
        "model": model.unwrap_or_default(),
        "max_tokens": 1024,
        "tools": [{
            "name": MAIN_ROUTE_TOOL,
            "description": "Return one probability per check id.",
            "input_schema": answers,
        }],
        "tool_choice": { "type": "tool", "name": MAIN_ROUTE_TOOL },
        "messages": [{ "role": "user", "content": [{ "type": "text", "text": text }] }],
    })
}

/// #278: `{ id → p }` out of a main-route reply's forced `tool_use` input.
///
/// Fail-open on the same terms as [`parse_yes_no_results`]: no `tool_use` block, no `input`, or
/// nothing in range is `None`, so the caller reports the reply unusable rather than reading an
/// omission as "met". An entry outside `0..=1` is dropped, not clamped — a clamped 1.4 would be a
/// confident yes nobody wrote.
#[must_use]
pub fn parse_tool_answers(body: &Value) -> Option<BTreeMap<String, f64>> {
    let input = body
        .get("content")?
        .as_array()?
        .iter()
        .find(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))?
        .get("input")?;
    let mut out = BTreeMap::new();
    for (id, v) in input.as_object()? {
        if let Some(p) = v
            .as_f64()
            .filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
        {
            out.insert(id.clone(), p);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// One check's P(yes), accepted across Hunch's two result shapes.
///
/// v1.6.2 answers a yesno check with `p_yes`. v2.1.0 keeps `p_yes` **and** adds the uniform
/// `answer` / `probability` / `reasoned` triple. `probability` is the confidence of the *answer*,
/// not P(yes): a check with `p_yes = 0.1` answers `"no"` at `probability = 0.9`. So `p_yes` is
/// read first, and the pair is only a fallback for a payload that omits it — `answer: null` (below
/// the caller's `min_probability`) is not a verdict, and a plain `probability` without an `answer`
/// is ambiguous and deliberately not guessed at. `reasoned` is informational and ignored here.
fn read_p_yes(result: &Value) -> Option<f64> {
    let in_unit = |p: f64| (p.is_finite() && (0.0..=1.0).contains(&p)).then_some(p);
    if let Some(p) = result.get("p_yes").and_then(Value::as_f64) {
        return in_unit(p);
    }
    let answer = result.get("answer")?.as_str()?;
    let probability = result.get("probability").and_then(Value::as_f64)?;
    match answer {
        "yes" => in_unit(probability),
        "no" => in_unit(1.0 - probability),
        _ => None,
    }
}

/// Pull `{ id → p_yes }` out of a `/v1/judge` response. `None` when `results` is missing or not an
/// object, when no entry yields a finite P(yes) in `0..=1`, or when the map comes back empty —
/// every "we could not read a verdict" case is the same fail-open `None`.
#[must_use]
pub fn parse_yes_no_results(body: &Value) -> Option<BTreeMap<String, f64>> {
    let results = body.get("results")?.as_object()?;
    let mut out = BTreeMap::new();
    for (id, r) in results {
        if let Some(p) = read_p_yes(r) {
            out.insert(id.clone(), p);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Is this probability an answer, or a shrug? A read in the middle band is the one `hunchBoolAccurate`
/// re-asks at max effort, because acting on a coin flip is the worst case.
#[must_use]
pub fn is_unsure(p: f64) -> bool {
    p > UNSURE_LOW && p < UNSURE_HIGH
}

/// Ask the judge one or more yes/no questions about one context. Returns `{ id → P(yes) }` for
/// every check that answered, or `None` when the judgement did not happen.
///
/// **Fail-open on every path.** An empty `checks` map is a successful empty result (no request is
/// made). Anything else that goes wrong — no transport, unreachable, non-2xx, timeout, bad shape —
/// is `None`.
#[cfg(feature = "live-transport")]
pub async fn judge_yes_no(
    context: &Value,
    checks: &BTreeMap<String, YesNoCheck>,
    cfg: &JudgeConfig,
    effort: Option<Effort>,
    timeout_ms: u64,
) -> Option<BTreeMap<String, f64>> {
    match judge_yes_no_outcome(context, checks, cfg, effort, timeout_ms).await {
        JudgeCall::Answered(map) => Some(map),
        // Every non-answer is `None` for the caller that only wants a verdict — a withheld key
        // included. The difference between the classes is carried by `judge_yes_no_outcome` to
        // the transport, which is what #679 (and #468's reported refusal) needs.
        JudgeCall::Unusable | JudgeCall::Unreachable | JudgeCall::KeyWithheld => None,
    }
}

/// #679: **why** a judge call produced no verdict — the distinction the `Option` return type erased.
///
/// The reporter's failure (issue #679, note 35226) is `JudgeCall::Unusable`: the request succeeded,
/// the service answered 200, and the payload carried no readable verdict because the model's whole
/// token budget went to a reasoning pass (`finish_reason=length`, `content=null`). Reporting that as
/// *unreachable* tells the operator to debug a network path that is fine, and — the actual bug —
/// makes the turn's ending an error instead of holding only the memory write.
#[cfg(feature = "live-transport")]
#[derive(Debug, Clone, PartialEq)]
pub enum JudgeCall {
    /// The judge answered with at least one usable probability.
    Answered(BTreeMap<String, f64>),
    /// The judge was **reached** and answered, but nothing in the reply was usable.
    Unusable,
    /// The judge could not be reached at all: no transport, connection failure, non-2xx, timeout.
    Unreachable,
    /// #468: the call was **refused before it was made** — the configured key would have gone out
    /// in cleartext to a host that is neither loopback nor private, so it was withheld and nothing
    /// was sent.
    ///
    /// Its own class rather than `Unreachable`: the operator's fix is not "check the network" but
    /// "point the URL at a loopback or private host, or drop the key". A caller that only wants a
    /// verdict treats it exactly as `Unreachable` (fail open, `None`).
    KeyWithheld,
}

/// #679: [`judge_yes_no`] with the failure **classified** instead of collapsed to `None`.
///
/// The classification rule is the wire's own: a `2xx` response means the service was reached and did
/// its job, so a body with no readable verdict is [`JudgeCall::Unusable`]; anything that prevented a
/// reply — no client, a build error, a non-2xx, a transport error, an unreadable JSON body — is
/// [`JudgeCall::Unreachable`].
#[cfg(feature = "live-transport")]
pub async fn judge_yes_no_outcome(
    context: &Value,
    checks: &BTreeMap<String, YesNoCheck>,
    cfg: &JudgeConfig,
    effort: Option<Effort>,
    timeout_ms: u64,
) -> JudgeCall {
    if checks.is_empty() {
        return JudgeCall::Answered(BTreeMap::new());
    }
    // #278: the route decides both the path and the body vocabulary. A judged service is posted the
    // `{context, checks}` object at `/v1/judge`; the main route is posted an ordinary Messages
    // request at `/v1/messages` and its verdict is read back out of the forced tool call.
    let (url, body) = if cfg.main_route {
        (
            format!("{}{}", cfg.url, MAIN_ROUTE_PATH),
            main_route_request_body(context, checks, cfg.model.as_deref()),
        )
    } else {
        (
            format!("{}/v1/judge", cfg.url),
            judge_request_body(context, checks, cfg.model.as_deref(), effort),
        )
    };
    // #468: refuse BEFORE anything is captured or sent. `jack vitals` already refuses to put the
    // API key on the wire in cleartext for a host that is neither loopback nor private (#434); the
    // live transport did not, so a gateway configured as `JACK_BASE_URL=http://public.example` put
    // the session's key on the wire in the clear while the probe that exists to vet exactly that
    // configuration reported the refusal. Same classifier (`jack_config::host`), so the two cannot
    // disagree.
    //
    // A refused key is a REPORTED error, never a silent downgrade to an unkeyed request: the
    // service would answer, and a verdict obtained without the credential the operator configured
    // would look like a healthy judge. `KeyWithheld` is its own class so the operator is sent to
    // the URL, not to the network.
    if cfg.api_key.is_some() && !jack_config::url_may_receive_bearer_key(&url) {
        let host = jack_config::host_of_url(&url).unwrap_or_else(|| "<no host>".to_string());
        // The HOST only — never the URL (it may carry userinfo) and never the key.
        crate::debug::emit(
            crate::debug::sink().as_deref(),
            &format!(
                "[dynmem] judge key withheld: {host} is neither loopback nor a private address \
                 and the request is cleartext http://; nothing was sent\n"
            ),
        );
        return JudgeCall::KeyWithheld;
    }
    // #455: capture the exact HTTP body the service receives (`{id, context, checks, …}`;
    // the HTTP arm has no correlation id). Activation is the same as the library seam —
    // `JACK_JUDGE_CAPTURE`, else `--debug`. A `None` path does no I/O.
    if let Some(fields) = body.as_object() {
        let capture = crate::judge_capture::capture_path(crate::debug::sink().is_some());
        let record = crate::judge_capture::request_record(None, fields);
        crate::judge_capture::append(capture.as_deref(), &record);
    }
    // #679: a client that cannot even be BUILT never reached the service, so this is
    // `Unreachable` — not a `?`, which this function's `JudgeCall` return type does not admit, and
    // not `Unusable`, which would claim the service answered.
    let Ok(client) = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .build()
    else {
        return JudgeCall::Unreachable;
    };
    let mut req = client.post(&url).header("content-type", "application/json");
    if let Some(key) = &cfg.api_key {
        req = req.bearer_auth(key);
    }
    let Some(resp) = req.json(&body).send().await.ok() else {
        return JudgeCall::Unreachable;
    };
    if !resp.status().is_success() {
        return JudgeCall::Unreachable;
    }
    // Reached: the service answered 2xx. From here a missing verdict is the SERVICE's reply being
    // unusable (the #679 reasoning-budget case), not a transport failure.
    let Some(body) = resp.json::<Value>().await.ok() else {
        return JudgeCall::Unusable;
    };
    match if cfg.main_route {
        parse_tool_answers(&body)
    } else {
        parse_yes_no_results(&body)
    } {
        Some(map) => JudgeCall::Answered(map),
        None => JudgeCall::Unusable,
    }
}

/// Without the `live-transport` feature there is no HTTP client, so the judge is simply **absent** —
/// and absence is fail-open: `None` (an empty `checks` map is still a successful empty result,
/// matching the live path). A build without the transport reaches no judge and the tier stays a
/// quiet no-op.
#[cfg(not(feature = "live-transport"))]
pub async fn judge_yes_no(
    _context: &Value,
    checks: &BTreeMap<String, YesNoCheck>,
    _cfg: &JudgeConfig,
    _effort: Option<Effort>,
    _timeout_ms: u64,
) -> Option<BTreeMap<String, f64>> {
    if checks.is_empty() {
        return Some(BTreeMap::new());
    }
    None
}

/// #679: the no-transport build's classification. A build with no HTTP client has no judge at all,
/// which is [`JudgeCall::Unreachable`] — never `Unusable`, because nothing was reached.
#[cfg(not(feature = "live-transport"))]
pub async fn judge_yes_no_outcome(
    _context: &Value,
    checks: &BTreeMap<String, YesNoCheck>,
    _cfg: &JudgeConfig,
    _effort: Option<Effort>,
    _timeout_ms: u64,
) -> JudgeCall {
    if checks.is_empty() {
        return JudgeCall::Answered(BTreeMap::new());
    }
    JudgeCall::Unreachable
}

/// #679: the classification type exists in both builds so the transport compiles either way.
#[cfg(not(feature = "live-transport"))]
#[derive(Debug, Clone, PartialEq)]
pub enum JudgeCall {
    /// The judge answered with at least one usable probability.
    Answered(BTreeMap<String, f64>),
    /// The judge was **reached** and answered, but nothing in the reply was usable.
    Unusable,
    /// The judge could not be reached at all.
    Unreachable,
    /// #468: the key was withheld — the URL was cleartext `http://` to a host that is neither
    /// loopback nor private. Present in both builds so the enum matches with or without the
    /// feature; without `live-transport` no request is ever built, so it is never returned.
    KeyWithheld,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn checks() -> BTreeMap<String, YesNoCheck> {
        let mut m = BTreeMap::new();
        m.insert(
            "q".to_string(),
            YesNoCheck::new("is it done?", "yes_if done", "no_if not done"),
        );
        m
    }

    #[test]
    fn config_defaults_to_loopback_and_reads_jack_names() {
        // Nothing set → the loopback default, no model, no key, HTTP mode.
        let cfg = judge_config_with(|_| None);
        assert_eq!(cfg.url, DEFAULT_JUDGE_URL);
        assert_eq!(cfg.model, None);
        assert_eq!(cfg.api_key, None);
        assert_eq!(cfg.mode, JudgeMode::Http);

        // A trailing slash is trimmed; model/key come through.
        let cfg = judge_config_with(|keys| match keys {
            k if k == JUDGE_URL_KEYS => Some("http://judge:9/".into()),
            k if k == JUDGE_MODEL_KEYS => Some("main".into()),
            k if k == JUDGE_API_KEY_KEYS => Some("sk-x".into()),
            _ => None,
        });
        assert_eq!(cfg.url, "http://judge:9");
        assert_eq!(cfg.model.as_deref(), Some("main"));
        assert_eq!(cfg.api_key.as_deref(), Some("sk-x"));

        // An empty/whitespace URL falls back to the default rather than an unusable base.
        assert_eq!(
            judge_config_with(|_| Some("   ".into())).url,
            DEFAULT_JUDGE_URL
        );
    }

    /// #838: with nothing judge-specific named, the judge rides the **main route** — the endpoint and
    /// model the session is already using — instead of the loopback default.
    ///
    /// The loopback address is only right on a machine that runs the service there. On an install
    /// whose only reachable endpoint is its gateway the loopback judge is unreachable, every check
    /// returns `None`, and the verdict that was supposed to steer the fold never arrives. Borrowing
    /// the main route is the one fallback that is not a guess: it is already proven reachable by the
    /// turn itself.
    ///
    /// An explicit judge selector still wins in both halves — an operator who names a judge must get
    /// the judge they named, not the session's own route.
    #[test]
    fn the_judge_borrows_the_main_route_when_it_names_none_of_its_own() {
        let cfg = judge_config_with(|keys| match keys {
            k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000/".into()),
            k if k == jack_config::MODEL_KEYS => Some("main-model".into()),
            _ => None,
        });
        assert_eq!(
            cfg.url, "http://gateway:4000",
            "the trailing slash is trimmed"
        );
        assert_eq!(cfg.model.as_deref(), Some("main-model"));

        // An explicit judge URL and model both outrank the borrowed ones.
        let cfg = judge_config_with(|keys| match keys {
            k if k == JUDGE_URL_KEYS => Some("http://judge:9".into()),
            k if k == JUDGE_MODEL_KEYS => Some("judge-model".into()),
            k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000".into()),
            k if k == jack_config::MODEL_KEYS => Some("main-model".into()),
            _ => None,
        });
        assert_eq!(cfg.url, "http://judge:9");
        assert_eq!(cfg.model.as_deref(), Some("judge-model"));

        // A whitespace-only judge URL is not a selection: it is trimmed away before the choice, so
        // it hands over to the main route rather than stranding the judge on the loopback default
        // (#278). The `trim` helper filters before `or`, which is what makes the blank case behave
        // like the absent one.
        let cfg = judge_config_with(|keys| match keys {
            k if k == JUDGE_URL_KEYS => Some("  ".into()),
            k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000".into()),
            _ => None,
        });
        assert_eq!(cfg.url, "http://gateway:4000");
        assert!(cfg.main_route);
    }

    /// #278: the route flags. The **main route is the default**; a named judge service, or a named
    /// library child, is an explicit local opt-in and takes the judge off the main route.
    ///
    /// `main_route` is load-bearing, not merely descriptive: it picks the request path and the body
    /// vocabulary, so a wrong value posts a judge-service body to a gateway (a 200 with no
    /// `results`) or a Messages body to a judge service.
    #[test]
    fn the_main_route_is_the_default_and_a_named_judge_leaves_it() {
        // Nothing named but a route: the route is ridden and flagged.
        let cfg = judge_config_with(|keys| {
            (keys == jack_config::BASE_URL_KEYS).then(|| "http://gateway:4000".into())
        });
        assert!(cfg.main_route, "a bare gateway is the main route");

        // A named judge service leaves it, even beside a gateway.
        let cfg = judge_config_with(|keys| match keys {
            k if k == JUDGE_URL_KEYS => Some("http://judge:9".into()),
            k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000".into()),
            _ => None,
        });
        assert!(
            !cfg.main_route,
            "an explicit judge URL is not the main route"
        );

        // So does a named library child: it is local, so there is no gateway to post to.
        let cfg = judge_config_with(|keys| match keys {
            k if k == JUDGE_MODE_KEYS => Some("library".into()),
            k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000".into()),
            _ => None,
        });
        assert!(!cfg.main_route, "the library child is never the main route");

        // With no route and no selector at all there is nothing to ride.
        assert!(!judge_config_with(|_| None).main_route);
    }

    /// #278: `configured` — the flag the stop gate reads to tell #649's "no judge is armed" from
    /// #679's conclude-and-hold.
    ///
    /// The main route **counts**: an operator who set a gateway and a model has an authority whether
    /// or not they ever heard of the judge. A borrowed route alone does not, because nothing told the
    /// gateway whom to answer as — that is a mis-addressed judge, not an armed one.
    #[test]
    fn the_main_route_arms_the_judge_but_a_bare_route_does_not() {
        let armed = judge_config_with(|keys| match keys {
            k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000".into()),
            k if k == jack_config::MODEL_KEYS => Some("main-model".into()),
            _ => None,
        });
        assert!(armed.main_route, "the route was borrowed");
        assert!(
            armed.configured,
            "a gateway plus a model is an armed judge (#278)"
        );

        // The route with no model: nothing to answer as, so not armed.
        assert!(
            !judge_config_with(|keys| {
                (keys == jack_config::BASE_URL_KEYS).then(|| "http://gateway:4000".into())
            })
            .configured,
            "a borrowed route with no model cannot answer and is not armed"
        );

        // Every explicit selector still arms it, as before.
        assert!(
            judge_config_with(|keys| (keys == JUDGE_URL_KEYS).then(|| "http://judge:9".into()))
                .configured,
            "an explicit judge URL is a configured authority"
        );
        assert!(
            judge_config_with(|keys| { (keys == JUDGE_MODE_KEYS).then(|| "library".into()) })
                .configured,
            "an explicit mode is a configured authority"
        );
    }

    /// #278: the main-route body is a Messages request with the verdict forced through the tool, and
    /// its reply is read from the `tool_use` input. Both halves are the inverse of each other here,
    /// so a change to one that the other does not follow is caught.
    #[test]
    fn the_main_route_body_forces_the_tool_and_its_reply_is_read_back() {
        let body =
            main_route_request_body(&serde_json::json!({ "turn": "x" }), &checks(), Some("m"));
        assert_eq!(body["model"], "m");
        assert_eq!(body["tool_choice"]["type"], "tool");
        assert_eq!(body["tool_choice"]["name"], MAIN_ROUTE_TOOL);
        let schema = &body["tools"][0]["input_schema"];
        assert_eq!(schema["type"], "object");
        assert!(
            schema["required"].as_array().is_some_and(|r| !r.is_empty()),
            "every check is required, or an omission reads as a verdict: {body}"
        );
        // The judge-service vocabulary must NOT be here: that shape gets a 200 with no `results`.
        assert!(body.get("checks").is_none());
        assert!(body.get("context").is_none());

        // The reply: the forced tool's input, read back as a map.
        let reply = serde_json::json!({
            "content": [
                { "type": "text", "text": "here you go" },
                { "type": "tool_use", "name": MAIN_ROUTE_TOOL, "input": { "pin": 0.8 } },
            ]
        });
        assert_eq!(
            parse_tool_answers(&reply).and_then(|m| m.get("pin").copied()),
            Some(0.8)
        );

        // Fail-open on every unusable shape: prose-only, out of range, and empty.
        assert_eq!(
            parse_tool_answers(&serde_json::json!({
                "content": [{ "type": "text", "text": "yes" }]
            })),
            None
        );
        assert_eq!(
            parse_tool_answers(&serde_json::json!({
                "content": [{ "type": "tool_use", "input": { "pin": 1.4 } }]
            })),
            None,
            "out of range is dropped, not clamped"
        );
        assert_eq!(
            parse_tool_answers(&serde_json::json!({
                "content": [{ "type": "tool_use", "input": {} }]
            })),
            None
        );
    }

    #[test]
    fn mode_resolves_to_library_only_on_an_explicit_value() {
        // Jack's own name wins; `library` (any case, padded) selects the in-process mode (#224).
        let lib = " Library ";
        let cfg = judge_config_with(|keys| (keys == JUDGE_MODE_KEYS).then(|| lib.into()));
        assert_eq!(cfg.mode, JudgeMode::Library);
        assert_eq!(cfg.mode.as_str(), "library");
        // Anything else — including a typo — is fail-safe to HTTP, never silently disabled.
        for v in ["http", "HTTP", "libary", "", "1"] {
            let cfg = judge_config_with(move |keys| (keys == JUDGE_MODE_KEYS).then(|| v.into()));
            assert_eq!(
                cfg.mode,
                JudgeMode::Http,
                "value {v:?} must fall back to http"
            );
        }
    }

    /// #454: a `jack-local` deployment exports `HUNCH_MODE=library` for its OWN Hunch use. Jack's
    /// judge reads only [`JUDGE_MODE_KEYS`] — Jack's own name — so the foreign export must leave
    /// the transport on the always-available HTTP path and must not count as an explicit choice.
    /// This is the #443 trap that resurfaced: the export used to switch the judge to `library`,
    /// where an unprovisioned child silently answers nothing.
    #[test]
    fn a_foreign_hunch_mode_never_selects_jacks_transport() {
        // A modeled environment: only the foreign key is exported.
        let env = |name: &str| (name == "HUNCH_MODE").then(|| "library".to_string());
        let cfg = judge_config_with(|keys| keys.iter().find_map(|key| env(key)));
        assert_eq!(
            cfg.mode,
            JudgeMode::Http,
            "HUNCH_MODE is Hunch's key, not Jack's; it must not select the transport"
        );
        assert!(
            !cfg.mode_explicit,
            "a foreign export is not an explicit selection of Jack's mode"
        );

        // Jack's own key still governs, even beside a foreign value that says otherwise.
        let env = |name: &str| match name {
            "JACK_JUDGE_MODE" => Some("library".to_string()),
            "HUNCH_MODE" => Some("http".to_string()),
            _ => None,
        };
        let cfg = judge_config_with(|keys| keys.iter().find_map(|key| env(key)));
        assert_eq!(cfg.mode, JudgeMode::Library);
        assert!(cfg.mode_explicit);
    }

    #[test]
    fn request_body_has_the_yesno_shape_and_omits_unset_fields() {
        let body = judge_request_body(&json!({"turn": "hi"}), &checks(), None, None);
        assert_eq!(body["context"]["turn"], "hi");
        assert_eq!(body["checks"]["q"]["kind"], "yesno");
        assert_eq!(body["checks"]["q"]["question"], "is it done?");
        assert_eq!(body["checks"]["q"]["yes_if"], "yes_if done");
        assert_eq!(body["checks"]["q"]["no_if"], "no_if not done");
        // model/effort omitted when unset, so the service's own default applies.
        assert!(body.get("model").is_none());
        assert!(body.get("effort").is_none());

        // …and present when set.
        let body = judge_request_body(&json!({}), &checks(), Some("main"), Some(Effort::Max));
        assert_eq!(body["model"], "main");
        assert_eq!(body["effort"], "max");
    }

    #[test]
    fn parse_reads_p_yes_and_rejects_bad_shapes() {
        let ok = json!({"results": {"q": {"p_yes": 0.97}, "r": {"p_yes": 0.02}}});
        let got = parse_yes_no_results(&ok).unwrap();
        assert_eq!(got["q"], 0.97);
        assert_eq!(got["r"], 0.02);

        // Every unreadable shape is the same fail-open None.
        assert!(parse_yes_no_results(&json!({})).is_none()); // no results
        assert!(parse_yes_no_results(&json!({"results": "no"})).is_none()); // not an object
        assert!(parse_yes_no_results(&json!({"results": {}})).is_none()); // empty
        assert!(parse_yes_no_results(&json!({"results": {"q": {}}})).is_none()); // no p_yes

        // an out-of-range or non-finite p_yes is dropped (and dropping the only one is None)
        assert!(parse_yes_no_results(&json!({"results": {"q": {"p_yes": 1.5}}})).is_none());
        assert!(parse_yes_no_results(&json!({"results": {"q": {"p_yes": "x"}}})).is_none());
        // one good entry survives beside a bad one
        let mixed = json!({"results": {"q": {"p_yes": 0.4}, "r": {"p_yes": 9}}});
        assert_eq!(parse_yes_no_results(&mixed).unwrap().len(), 1);
    }

    /// #455: the v2.1.0 payload adds `answer`/`probability`/`reasoned` beside `p_yes`. Reading
    /// `p_yes` alone would still work for yesno, but the pair must parse too, and `probability` is
    /// the confidence of the ANSWER — so an `"answer":"no"` at `probability:0.9` is P(yes)=0.1,
    /// not 0.9. `answer:null` (under the caller's floor) is not a verdict.
    #[test]
    fn parse_accepts_the_v2_answer_probability_and_reasoned_payload() {
        // v2.1.0's real yesno shape: p_yes is still present and wins over the derived pair.
        let v2 = json!({"results": {"pin": {
            "kind": "yesno", "p_yes": 0.93, "answer": "yes", "probability": 0.93, "reasoned": true
        }}});
        assert_eq!(parse_yes_no_results(&v2).unwrap()["pin"], 0.93);

        // A payload that omits p_yes still parses: probability is the ANSWER's confidence.
        let yes =
            json!({"results": {"pin": {"answer": "yes", "probability": 0.8, "reasoned": false}}});
        assert_eq!(parse_yes_no_results(&yes).unwrap()["pin"], 0.8);
        let no =
            json!({"results": {"pin": {"answer": "no", "probability": 0.9, "reasoned": true}}});
        let p_yes = parse_yes_no_results(&no).unwrap()["pin"];
        assert!(
            (p_yes - 0.1).abs() < 1e-9,
            "answer=no, probability=0.9 is P(yes)=0.1, got {p_yes}"
        );

        // `answer: null` (below min_probability) is a shrug, not a yes and not a no.
        assert!(parse_yes_no_results(
            &json!({"results": {"pin": {"answer": null, "probability": 0.9}}})
        )
        .is_none());
        // `probability` without an `answer` is ambiguous: never guessed at.
        assert!(parse_yes_no_results(&json!({"results": {"pin": {"probability": 0.9}}})).is_none());
        // An unknown answer spelling is not a verdict either.
        assert!(parse_yes_no_results(
            &json!({"results": {"pin": {"answer": "maybe", "probability": 0.9}}})
        )
        .is_none());
    }

    #[test]
    fn is_unsure_is_the_open_middle_band() {
        assert!(!is_unsure(0.15));
        assert!(!is_unsure(0.85));
        assert!(is_unsure(0.5));
        assert!(!is_unsure(0.0));
        assert!(!is_unsure(1.0));
    }

    #[test]
    fn effort_wire_spellings() {
        assert_eq!(Effort::Low.as_str(), "low");
        assert_eq!(Effort::High.as_str(), "high");
        assert_eq!(Effort::Max.as_str(), "max");
    }

    #[tokio::test]
    async fn empty_checks_is_an_empty_success_with_no_request() {
        let cfg = JudgeConfig {
            url: "http://unused".into(),
            model: None,
            api_key: None,
            mode: JudgeMode::Http,
            mode_explicit: true,
            configured: true,
            main_route: false,
        };
        let empty = BTreeMap::new();
        assert_eq!(
            judge_yes_no(&json!({}), &empty, &cfg, None, 1000).await,
            Some(BTreeMap::new())
        );
    }

    #[cfg(not(feature = "live-transport"))]
    #[tokio::test]
    async fn without_live_transport_the_judge_is_absent_and_fail_open() {
        let cfg = JudgeConfig {
            url: "http://unused".into(),
            model: None,
            api_key: None,
            mode: JudgeMode::Http,
            mode_explicit: true,
            configured: true,
            main_route: false,
        };
        assert_eq!(
            judge_yes_no(&json!({}), &checks(), &cfg, None, 1000).await,
            None
        );
    }
}
