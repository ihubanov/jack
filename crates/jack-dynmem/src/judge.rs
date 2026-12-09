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
}

/// Resolve the judge config through a caller-supplied key getter — the pure, testable core of
/// [`judge_config`] (same shape as [`jack_config::first_set`]). Unlike the embedding tier there is
/// **always** a config: the URL defaults to the service's loopback address.
#[must_use]
pub fn judge_config_with(get: impl Fn(&[&str]) -> Option<String>) -> JudgeConfig {
    // #838: the judge rides the **main route** when nothing judge-specific is named. The loopback
    // default is only correct on a machine that actually runs the service there; on an install whose
    // only reachable endpoint is the gateway, a loopback judge is unreachable, every check returns
    // `None`, and the verdicts that were supposed to steer the fold never arrive. The base URL is
    // the same endpoint the turn itself uses, so falling back to it is the one guess that is not a
    // guess. An explicit judge URL still wins.
    //
    // `configured` deliberately stays keyed on the judge selectors: it answers "did the operator
    // name an authority for this judge", which the stop gate reads, and a gateway the operator set
    // for a different purpose does not become one by being borrowed here.
    let url = get(JUDGE_URL_KEYS)
        .or_else(|| get(jack_config::BASE_URL_KEYS))
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| DEFAULT_JUDGE_URL.to_string());
    let model = get(JUDGE_MODEL_KEYS)
        .filter(|m| !m.is_empty())
        // #838: same reasoning one level down — a judge with no model of its own answers as the
        // session's model, which is the model the session is already paying for.
        .or_else(|| get(jack_config::MODEL_KEYS).filter(|m| !m.is_empty()));
    let api_key = get(JUDGE_API_KEY_KEYS).filter(|k| !k.is_empty());
    let mode_env = get(JUDGE_MODE_KEYS);
    let mode_explicit = mode_env.is_some();
    let mode = mode_env.map(|m| parse_judge_mode(&m)).unwrap_or_default();
    // #679: any judge selector named by the environment is an authority the operator configured.
    // With none named, the URL above is merely a default — `DEFAULT_JUDGE_URL`, or the borrowed main
    // route — not a selection — so nothing was configured and the gate must keep #649's "no judge is
    // armed" refusal instead of concluding the turn as if a configured judge had failed.
    //
    // #838: this is why `model` above is not read here directly. Borrowing the session's model makes
    // `model` non-`None` on virtually every install, and counting it would arm the stop gate
    // everywhere and spend a refusal budget on a judge nobody asked for.
    let configured = get(JUDGE_URL_KEYS).is_some_and(|u| !u.trim().is_empty())
        || get(JUDGE_MODEL_KEYS).is_some_and(|m| !m.is_empty())
        || api_key.is_some()
        || mode_explicit;
    JudgeConfig {
        url,
        model,
        api_key,
        mode,
        mode_explicit,
        configured,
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
        // Both non-answers are `None` for the caller that only wants a verdict. The difference is
        // carried by `judge_yes_no_outcome` to the transport, which is what #679 needs.
        JudgeCall::Unusable | JudgeCall::Unreachable => None,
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
    let url = format!("{}/v1/judge", cfg.url);
    let body = judge_request_body(context, checks, cfg.model.as_deref(), effort);
    // #455: capture the exact HTTP body the judge service receives (`{id, context, checks, …}`;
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
    match parse_yes_no_results(&body) {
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

        // A whitespace-only judge URL is not a selection, so it loses to whatever `or_else` falls
        // back to. Note the order: the filter runs AFTER the borrow, so a blank judge URL does not
        // hand over to the main route — it falls to the loopback default, exactly as a blank judge
        // URL did before #838. The main route is only reached when the key is absent outright.
        assert_eq!(
            judge_config_with(|keys| match keys {
                k if k == JUDGE_URL_KEYS => Some("  ".into()),
                k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000".into()),
                _ => None,
            })
            .url,
            DEFAULT_JUDGE_URL
        );
    }

    /// #838: `configured` stays keyed on the **judge** selectors alone.
    ///
    /// It answers "did the operator name an authority for this judge", which the stop gate reads. A
    /// gateway set for some other purpose does not become a judge authority by being borrowed, so a
    /// borrowed judge must still report itself unconfigured on that flag.
    #[test]
    fn a_borrowed_route_does_not_make_the_judge_configured() {
        let cfg = judge_config_with(|keys| match keys {
            k if k == jack_config::BASE_URL_KEYS => Some("http://gateway:4000".into()),
            k if k == jack_config::MODEL_KEYS => Some("main-model".into()),
            _ => None,
        });
        assert_eq!(cfg.url, "http://gateway:4000", "the route was borrowed");
        assert!(
            !cfg.configured,
            "a borrowed route is not an configured judge authority"
        );

        // Naming the judge makes it configured, as before.
        assert!(
            judge_config_with(|keys| (keys == JUDGE_URL_KEYS).then(|| "http://judge:9".into()))
                .configured,
            "an explicit judge URL is a configured authority"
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
        };
        assert_eq!(
            judge_yes_no(&json!({}), &checks(), &cfg, None, 1000).await,
            None
        );
    }
}
