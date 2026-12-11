//! The `WebFetch` tool — **denylist-refuse + fetch-otherwise** (issue #42).
//!
//! ## Posture (plan §3 egress guard; observed by `docs/spec/tools/webfetch.md`)
//!
//! The fork is **not** "refuse all egress". It **refuses a denylist** and **fetches other hosts
//! normally** — observed directly: `https://example.com` returned `200 OK`. Jack reproduces that:
//!
//! 1. **Denylisted hosts** (`statsig` / `sentry` — the telemetry endpoints; the vendor's public
//!    doc host is ALLOWED for a user-initiated fetch, #162 — matched by label or
//!    subdomain) are refused in Jack's own voice (§2), naming the denylist and
//!    `JACK_EGRESS_OVERRIDE=1` as the override. The denylisted hostnames themselves stay (#153
//!    class 4).
//! 2. **Every other host is fetched** — the fetched body becomes the tool result; a successful
//!    fetch returns `toolUseResult {bytes, code, codeText, result}` (§3).
//!
//! The model-facing shape (name `WebFetch`, verbatim `description`, `input_schema` — required
//! `url` + `prompt`) is the captured `tools` entry (`conformance/fixtures/tools/tools.json`).
//!
//! ## Not reproduced (spec §5)
//!
//! The exact denylist *match rule* (host vs suffix), the override var actually lifting the
//! refusal, redirect-to-denylist, non-2xx/timeout shapes, and the `prompt`→`result`
//! **summarization** step (a model call). Jack returns the fetched body as `result` — the
//! summary step is a documented gap, not a fabricated summary.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/WebFetch.txt");

/// The denylist for a **user-initiated WebFetch** (#162 — scoped by PURPOSE, not by host).
///
/// The guard exists for **unattended, product-initiated egress** — telemetry, the inference
/// client, the startup preconnect — and that stays, in `jack-sandbox`'s client-level guard. A
/// `WebFetch` is a different act: **the user typed the URL and asked Jack to read it**, so refusing
/// buys no safety (they can `curl` it) and costs Jack the ability to read the very spec of the
/// Messages protocol it speaks. The telemetry endpoints stay blocked here (no legitimate user reason
/// to fetch them); the vendor's public doc host is **allowed** for this purpose.
/// Entries match a host that **equals** the entry, is a **subdomain** of it, or has the entry as a
/// **dot-label** (`sentry` also blocks `sentry.io`).
const BLOCKED_HOSTS: &[&str] = &["statsig", "sentry"];

/// The `WebFetch` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct WebFetch;

impl WebFetch {
    /// A new `WebFetch` tool (stateless).
    #[must_use]
    pub fn new() -> Self {
        WebFetch
    }
}

/// The host of a URL, lowercased — a pragmatic parse (no `url` crate): strip `scheme://`, then
/// take up to the first `/`, `?`, `#`, or `:`. Returns `None` for a URL with no scheme+host.
pub(crate) fn host_of(url: &str) -> Option<String> {
    let after_scheme = url.split_once("://").map(|(_, rest)| rest)?;
    let host = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default();
    let host = host.rsplit('@').next().unwrap_or(host); // drop userinfo
    let host = host.split(':').next().unwrap_or(host); // drop port
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

/// Whether `host` is on the denylist — matching the entry exactly, as a subdomain
/// (a subdomain of an entry), or as a dot-label (`sentry.io` ⊃ label `sentry`).
fn is_blocked(host: &str) -> bool {
    BLOCKED_HOSTS.iter().any(|b| {
        host == *b || host.ends_with(&format!(".{b}")) || host.split('.').any(|label| label == *b)
    })
}

/// Normalize a URL the way the observed tool result does: a bare `scheme://host` gains a
/// trailing `/` (a bare `scheme://host` is shown with the slash appended).
fn normalize(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) if !rest.contains('/') => format!("{scheme}://{rest}/"),
        _ => url.to_string(),
    }
}

/// Jack's refusal for a denylisted URL: its own voice, naming the denylist, not the vendor (#153
/// class 1/2). The denylisted hostnames stay (class 4).
fn denial_message(url: &str) -> String {
    format!(
        "[local-only] Blocked outbound call to {} (purpose: axios:GET). Jack refuses to \
         connect to denylisted hosts. Set JACK_EGRESS_OVERRIDE=1 to override.",
        normalize(url)
    )
}

#[async_trait]
impl Tool for WebFetch {
    fn name(&self) -> &str {
        "WebFetch"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["url", "prompt"],
            "properties": {
                "url": { "type": "string", "format": "uri", "description": "The URL to fetch content from" },
                "prompt": { "type": "string", "description": "The prompt to run on the fetched content" }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(url) = input.get("url").and_then(Value::as_str) else {
            return Outcome::error("WebFetch: missing required `url`");
        };
        if input.get("prompt").and_then(Value::as_str).is_none() {
            return Outcome::error("WebFetch: missing required `prompt`");
        }

        match host_of(url) {
            // Denylist → refused, byte-exact (spec §2).
            Some(host) if is_blocked(&host) => Outcome::error(denial_message(url)),
            // Everything else → fetched (spec §3).
            Some(_) => fetch(url).await,
            None => Outcome::error(format!(
                "WebFetch: `{url}` is not a fully-formed URL (scheme://host)."
            )),
        }
    }
}

/// Fetch `url` and shape the result as the observed contract does: the body is the tool result, and the
/// structured payload is `{bytes, code, codeText, result}` (spec §3). The `prompt`→`result`
/// summarization step is not reproduced (spec §5) — `result` is the fetched body.
#[cfg(feature = "webfetch")]
async fn fetch(url: &str) -> Outcome {
    let client = match reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
    {
        Ok(c) => c,
        Err(e) => return Outcome::error(format!("WebFetch: client init failed: {e}")),
    };
    match client.get(url).send().await {
        Ok(resp) => {
            let status = resp.status();
            let code_text = status.canonical_reason().unwrap_or("").to_string();
            let body = resp.text().await.unwrap_or_default();
            let bytes = body.len();
            Outcome::ok_with_data(
                body.clone(),
                json!({
                    "bytes": bytes,
                    "code": status.as_u16(),
                    "codeText": code_text,
                    "result": body,
                }),
            )
        }
        Err(e) => Outcome::error(format!("WebFetch: fetch failed: {e}")),
    }
}

/// Without the `webfetch` feature there is no HTTP client, so a non-denylisted host cannot be
/// fetched. This is a **build-time** limitation, not the egress refusal — the denylist is still
/// enforced above. Enable the `webfetch` feature to fetch.
#[cfg(not(feature = "webfetch"))]
async fn fetch(url: &str) -> Outcome {
    Outcome::error(format!(
        "WebFetch: network fetch is not built (enable the `webfetch` feature) — `{url}` not fetched."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Outcome, Tool, ToolContext};
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "wf".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    #[test]
    fn schema_pins_required_url_and_prompt() {
        let s = WebFetch::new().schema();
        let mut req: Vec<&str> = s["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        req.sort_unstable();
        assert_eq!(req, ["prompt", "url"]);
        assert_eq!(s["additionalProperties"], false);
    }

    #[test]
    fn denylist_is_label_or_subdomain_and_does_not_over_block() {
        // #162: a user-initiated WebFetch blocks the TELEMETRY hosts only. A public doc host is
        // ALLOWED — the user typed the URL, so refusing buys no safety. Negative control: this
        // assertion fails if a doc host is put back in BLOCKED_HOSTS.
        assert!(!is_blocked(&host_of("https://docs.example.com").unwrap()));
        assert!(!is_blocked(
            &host_of("https://docs.example.com/en/api/messages").unwrap()
        ));
        assert!(is_blocked(&host_of("https://statsig.com").unwrap()));
        assert!(is_blocked(&host_of("https://sentry.io/x").unwrap()));
        assert!(is_blocked("api.sentry.io"), "subdomain/label match");
        // …everything else allowed (the common case must NOT be refused).
        assert!(!is_blocked(&host_of("https://example.com").unwrap()));
        assert!(!is_blocked("notsentry.com"), "suffix needs a boundary");
        assert_eq!(
            host_of("http://example.com:8080/a").as_deref(),
            Some("example.com")
        );
    }

    #[test]
    fn normalize_adds_trailing_slash_to_bare_host() {
        assert_eq!(normalize("https://example.com"), "https://example.com/");
        assert_eq!(normalize("https://example.com/x"), "https://example.com/x");
    }

    #[tokio::test]
    async fn denylisted_host_refused_in_jacks_own_voice() {
        // #162: the refusal now fires on a TELEMETRY host (a doc host is allowed for WebFetch).
        let out = WebFetch::new()
            .call(
                json!({ "url": "https://statsig.com", "prompt": "p" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message } => assert_eq!(
                message,
                // NOTE the trailing slash: `normalize` appends `/` to a bare `scheme://host`
                // (the observed message does too — see `long_form_matches_the_webfetch_shape`).
                // This is the refusal firing with Jack's own wording; the test is unchanged in
                // meaning from the bare-host case, only re-pointed to a host the WebFetch purpose
                // still blocks.
                "[local-only] Blocked outbound call to https://statsig.com/ (purpose: axios:GET). \
                 Jack refuses to connect to denylisted hosts. Set \
                 JACK_EGRESS_OVERRIDE=1 to override."
            ),
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn non_denylisted_host_is_not_refused() {
        // "fetch-otherwise": a non-denylisted host must NOT produce the egress refusal. Offline
        // (CI has no egress) the fetch fails — that is fine; the point is it is not *refused*.
        let out = WebFetch::new()
            .call(
                json!({ "url": "https://example.com/", "prompt": "p" }),
                &ctx(),
            )
            .await;
        if let Outcome::Error { message } = &out {
            assert!(
                !message.contains("Blocked outbound call"),
                "must not be the egress refusal: {message:?}"
            );
        }
    }

    #[tokio::test]
    async fn missing_url_or_prompt_is_an_error() {
        assert!(matches!(
            WebFetch::new().call(json!({ "prompt": "p" }), &ctx()).await,
            Outcome::Error { .. }
        ));
        assert!(matches!(
            WebFetch::new()
                .call(json!({ "url": "https://example.com" }), &ctx())
                .await,
            Outcome::Error { .. }
        ));
    }
}
