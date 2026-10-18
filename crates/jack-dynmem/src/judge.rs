//! The **judge client** (#221/#224) — the one place Jack asks a model for a *calibrated* yes/no.
//!
//! A port of the operator's own `judge/hunch.ts` (operator-authored, not vendor-forked, so the
//! clean-room discipline is not engaged). The judge turns a typed question into the probability
//! that its answer is *yes*, read off a model's constrained verdict token; the active-thread tier
//! ([`crate::thread`]) is its first caller, but the client is deliberately generic so the recall /
//! sufficiency checks share one call shape.
//!
//! # The wire contract
//!
//! One `POST <url>/v1/judge` carrying a shared `context` and a map of [`YesNoCheck`]s, answered by
//! `{ "results": { "<id>": { "p_yes": <0..1> } } }`. Checks over a shared context run in parallel
//! on a cached prefix, so asking several about one turn costs barely more than asking one — ask
//! everything you might want in a single call.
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
}

/// Resolve the judge config through a caller-supplied key getter — the pure, testable core of
/// [`judge_config`] (same shape as [`jack_config::first_set`]). Unlike the embedding tier there is
/// **always** a config: the URL defaults to the service's loopback address.
#[must_use]
pub fn judge_config_with(get: impl Fn(&[&str]) -> Option<String>) -> JudgeConfig {
    let url = get(JUDGE_URL_KEYS)
        .map(|u| u.trim().trim_end_matches('/').to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| DEFAULT_JUDGE_URL.to_string());
    let model = get(JUDGE_MODEL_KEYS).filter(|m| !m.is_empty());
    let api_key = get(JUDGE_API_KEY_KEYS).filter(|k| !k.is_empty());
    JudgeConfig {
        url,
        model,
        api_key,
    }
}

/// Resolve the judge config from the process environment.
#[must_use]
pub fn judge_config() -> JudgeConfig {
    judge_config_with(env_first_set)
}

/// The wire object for one check: `{kind:"yesno", question, yes_if, no_if}`.
fn check_value(c: &YesNoCheck) -> Value {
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

/// Pull `{ id → p_yes }` out of a `/v1/judge` response. `None` when `results` is missing or not an
/// object, when no entry carries a finite `p_yes` in `0..=1`, or when the map comes back empty —
/// every "we could not read a verdict" case is the same fail-open `None`.
#[must_use]
pub fn parse_yes_no_results(body: &Value) -> Option<BTreeMap<String, f64>> {
    let results = body.get("results")?.as_object()?;
    let mut out = BTreeMap::new();
    for (id, r) in results {
        if let Some(p) = r.get("p_yes").and_then(Value::as_f64) {
            if p.is_finite() && (0.0..=1.0).contains(&p) {
                out.insert(id.clone(), p);
            }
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
    if checks.is_empty() {
        return Some(BTreeMap::new());
    }
    let url = format!("{}/v1/judge", cfg.url);
    let body = judge_request_body(context, checks, cfg.model.as_deref(), effort);
    let mut req = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(timeout_ms))
        .build()
        .ok()?
        .post(&url)
        .header("content-type", "application/json");
    if let Some(key) = &cfg.api_key {
        req = req.bearer_auth(key);
    }
    let resp = req.json(&body).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: Value = resp.json().await.ok()?;
    parse_yes_no_results(&body)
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
        // Nothing set → the loopback default, no model, no key.
        let cfg = judge_config_with(|_| None);
        assert_eq!(cfg.url, DEFAULT_JUDGE_URL);
        assert_eq!(cfg.model, None);
        assert_eq!(cfg.api_key, None);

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
        };
        assert_eq!(
            judge_yes_no(&json!({}), &checks(), &cfg, None, 1000).await,
            None
        );
    }
}
