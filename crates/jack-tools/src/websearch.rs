//! The `WebSearch` tool — a SearXNG JSON-API search (#316).
//!
//! The observed surface is a search tool whose results come back as a short list of title, URL
//! and snippet; the service is self-hosted and its address is configuration, not a constant. Jack
//! reproduces that over **SearXNG's JSON API** (`/search?q=…&format=json`):
//!
//! 1. The endpoint is [`SETTING`] (`http://localhost:8484` when unset).
//! 2. Results are capped at [`MAX_RESULTS`], filtered by the optional `allowed_domains` /
//!    `blocked_domains` arguments, and rendered as one entry per result.
//! 3. Every failure is **named**: the message carries the URL that was tried and the setting that
//!    changes it, so an unreachable instance is never a silent empty answer. An empty result set
//!    is one retry with [`FALLBACK_CATEGORIES`], and a still-empty answer names the engines the
//!    instance reported unresponsive.
//!
//! The model-facing shape (name `WebSearch`, verbatim `description`, `input_schema`) is the
//! captured `tools` entry (`conformance/fixtures/tools/tools.json`); the description is a
//! `{{current_month_year}}` scaffold rendered once per session like the #304 descriptions, because
//! the captured text tells the model which year "recent" means.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::description::DescriptionEnv;
use crate::{Outcome, Tool, ToolContext};

/// The setting that names the SearXNG base URL.
pub const SETTING: &str = "JACK_SEARCH_URL";

/// The default SearXNG base URL when [`SETTING`] is unset or empty.
pub const DEFAULT_ENDPOINT: &str = "http://localhost:8484";

/// How many results one search returns at most.
pub const MAX_RESULTS: usize = 8;

/// The `WebSearch` tool (stateless apart from its rendered description and endpoint override).
#[derive(Debug, Clone)]
pub struct WebSearch {
    description: String,
    /// A test/deployment override; `None` reads [`SETTING`] at call time.
    endpoint: Option<String>,
}

impl Default for WebSearch {
    fn default() -> Self {
        Self::new()
    }
}

impl WebSearch {
    /// A tool described for the running session.
    #[must_use]
    pub fn new() -> Self {
        let cwd = std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."));
        Self::with_env(&DescriptionEnv::from_process(&cwd))
    }

    /// A tool whose description is rendered for `env` (#304 × #316).
    #[must_use]
    pub fn with_env(env: &DescriptionEnv) -> Self {
        Self {
            description: crate::description::websearch(env),
            endpoint: None,
        }
    }

    /// Pin the endpoint instead of reading [`SETTING`] — the test seam.
    #[must_use]
    pub fn with_endpoint(mut self, endpoint: impl Into<String>) -> Self {
        self.endpoint = Some(endpoint.into());
        self
    }

    /// The base URL this call uses: the override, then [`SETTING`], then the default.
    fn endpoint(&self) -> String {
        let configured = self.endpoint.clone().or_else(|| {
            std::env::var(SETTING)
                .ok()
                .filter(|value| !value.trim().is_empty())
        });
        let base = configured.unwrap_or_else(|| DEFAULT_ENDPOINT.to_string());
        base.trim_end_matches('/').to_string()
    }
}

/// One search hit, as the JSON API reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Hit {
    title: String,
    url: String,
    snippet: String,
}

/// Percent-encode a query for the `q=` parameter (RFC 3986 unreserved set kept).
fn percent_encode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char);
            }
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// The SearXNG request URL for `query` against `endpoint`.
fn search_url(endpoint: &str, query: &str) -> String {
    format!(
        "{}/search?q={}&format=json",
        endpoint.trim_end_matches('/'),
        percent_encode(query)
    )
}

/// The categories a retry asks for when the instance's default set answers with nothing.
///
/// An instance whose default category holds only rate-limited or CAPTCHA'd engines answers
/// `200` with an empty `results` array; the engines that still work often sit in another
/// category. Asking for both in one request keeps a single retry (#316 live check).
const FALLBACK_CATEGORIES: &str = "general,web";

/// The retry URL: the same query, plus [`FALLBACK_CATEGORIES`].
fn search_url_with_categories(endpoint: &str, query: &str, categories: &str) -> String {
    format!(
        "{}/search?q={}&format=json&categories={}",
        endpoint.trim_end_matches('/'),
        percent_encode(query),
        categories
    )
}

/// One JSON API answer: the hits worth rendering and the engines that refused to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Payload {
    hits: Vec<Hit>,
    /// `unresponsive_engines` as `engine (reason)`; empty when every engine answered.
    unresponsive: Vec<String>,
}

/// Parse the JSON API body; a body that is not the JSON shape is an error naming why.
fn parse_payload(body: &str) -> Result<Payload, String> {
    let parsed: Value =
        serde_json::from_str(body).map_err(|e| format!("the body is not JSON ({e})"))?;
    let results = parsed
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| "the body carries no `results` array".to_string())?;
    let hits = results
        .iter()
        .map(|entry| Hit {
            title: entry["title"].as_str().unwrap_or_default().to_string(),
            url: entry["url"].as_str().unwrap_or_default().to_string(),
            snippet: entry["content"].as_str().unwrap_or_default().to_string(),
        })
        .filter(|hit| !hit.url.is_empty())
        .collect();
    let unresponsive = parsed
        .get("unresponsive_engines")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let row = row.as_array()?;
                    let engine = row.first()?.as_str()?;
                    Some(match row.get(1).and_then(Value::as_str) {
                        Some(reason) if !reason.is_empty() => format!("{engine} ({reason})"),
                        _ => engine.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Payload { hits, unresponsive })
}

/// Whether `url`'s host is `domain` or a subdomain of it (`example.com` covers `docs.example.com`).
fn host_matches(url: &str, domain: &str) -> bool {
    let domain = domain
        .trim()
        .trim_start_matches("*.")
        .trim_start_matches('.');
    if domain.is_empty() {
        return false;
    }
    match crate::webfetch::host_of(url) {
        Some(host) => {
            let domain = domain.to_ascii_lowercase();
            host == domain || host.ends_with(&format!(".{domain}"))
        }
        None => false,
    }
}

/// Keyword lists from the schema; absent or non-array values are an empty filter.
fn domain_list(input: &Value, key: &str) -> Vec<String> {
    input
        .get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Apply the allowed/blocked domain filters, then cap.
fn filter_hits(hits: Vec<Hit>, allowed: &[String], blocked: &[String]) -> Vec<Hit> {
    hits.into_iter()
        .filter(|hit| allowed.is_empty() || allowed.iter().any(|d| host_matches(&hit.url, d)))
        .filter(|hit| !blocked.iter().any(|d| host_matches(&hit.url, d)))
        .take(MAX_RESULTS)
        .collect()
}

/// What a failed search found before it gave up: the empty set, and why it was empty.
struct Empty {
    /// Engines the instance reported as unresponsive, as `engine (reason)`.
    unresponsive: Vec<String>,
    /// A category retry ran and came back empty too.
    retried: bool,
}

/// The model-facing rendering: one numbered entry, its URL, and the snippet beneath it.
fn render(
    query: &str,
    hits: &[Hit],
    allowed: &[String],
    blocked: &[String],
    empty: &Empty,
) -> String {
    if hits.is_empty() {
        let filters = if allowed.is_empty() && blocked.is_empty() {
            String::new()
        } else {
            format!(
                " after domain filters (allowed: {}; blocked: {})",
                if allowed.is_empty() {
                    "any".to_string()
                } else {
                    allowed.join(", ")
                },
                if blocked.is_empty() {
                    "none".to_string()
                } else {
                    blocked.join(", ")
                }
            )
        };
        let mut out = format!("No results for `{query}`{filters}.");
        if empty.retried {
            out.push_str(&format!(
                " Also retried with `categories={FALLBACK_CATEGORIES}`."
            ));
        }
        if !empty.unresponsive.is_empty() {
            out.push_str(&format!(
                " The instance reported unresponsive engines: {}.",
                empty.unresponsive.join(", ")
            ));
        }
        return out;
    }
    let mut out = format!("{} result(s) for `{query}`:\n", hits.len());
    for (index, hit) in hits.iter().enumerate() {
        out.push_str(&format!("\n{}. {}\n   {}\n", index + 1, hit.title, hit.url));
        if !hit.snippet.is_empty() {
            out.push_str(&format!("   {}\n", hit.snippet.replace('\n', " ")));
        }
    }
    out
}

#[async_trait]
impl Tool for WebSearch {
    fn name(&self) -> &str {
        "WebSearch"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["query"],
            "properties": {
                "query": { "type": "string", "minLength": 2, "description": "The search query to use" },
                "allowed_domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Only include search results from these domains"
                },
                "blocked_domains": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Never include search results from these domains"
                }
            }
        })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Outcome {
        let Some(query) = input.get("query").and_then(Value::as_str) else {
            return Outcome::error("WebSearch: missing required `query`");
        };
        let query = query.trim();
        if query.chars().count() < 2 {
            return Outcome::error("WebSearch: `query` must be at least 2 characters");
        }
        let allowed = domain_list(&input, "allowed_domains");
        let blocked = domain_list(&input, "blocked_domains");
        let base = self.endpoint();
        let url = search_url(&base, query);

        let body = match query_server(&url, &base).await {
            Ok(body) => body,
            Err(message) => return Outcome::error(message),
        };
        let mut payload = match parse_payload(&body) {
            Ok(payload) => payload,
            Err(why) => {
                return Outcome::error(format!(
                    "WebSearch: SearXNG at {base} answered with a body that is not the JSON API \
                     shape — {why}. Set {SETTING} to a SearXNG instance with the JSON API enabled."
                ))
            }
        };
        // An instance whose default category holds only dead engines answers 200 with no
        // results. One retry against the fallback categories turns that into a real answer;
        // a retry that also comes back empty is reported as such, never as a bare "no results".
        let mut retried = false;
        if payload.hits.is_empty() {
            retried = true;
            let retry = search_url_with_categories(&base, query, FALLBACK_CATEGORIES);
            if let Ok(body) = query_server(&retry, &base).await {
                if let Ok(next) = parse_payload(&body) {
                    payload = next;
                }
            }
        }
        let hits = filter_hits(payload.hits, &allowed, &blocked);
        let empty = Empty {
            unresponsive: payload.unresponsive,
            retried,
        };
        let data = json!({
            "query": query,
            "count": hits.len(),
            "results": hits
                .iter()
                .map(|hit| json!({
                    "title": hit.title.clone(),
                    "url": hit.url.clone(),
                    "snippet": hit.snippet.clone(),
                }))
                .collect::<Vec<_>>(),
        });
        Outcome::ok_with_data(render(query, &hits, &allowed, &blocked, &empty), data)
    }
}

/// GET `url` and return the body, with every failure naming the URL and the setting (#316.3).
#[cfg(feature = "webfetch")]
async fn query_server(url: &str, base: &str) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()
        .map_err(|e| {
            format!("WebSearch: HTTP client init failed ({e}); SearXNG at {base} was not queried.")
        })?;
    let response = client.get(url).send().await.map_err(|e| {
        format!(
            "WebSearch: could not reach SearXNG at {base} ({e}). Set {SETTING} to a reachable \
             SearXNG instance (default {DEFAULT_ENDPOINT})."
        )
    })?;
    let status = response.status();
    if !status.is_success() {
        let reason = status.canonical_reason().unwrap_or("");
        return Err(format!(
            "WebSearch: SearXNG at {base} answered HTTP {} {reason}. Set {SETTING} to a reachable \
             SearXNG instance (default {DEFAULT_ENDPOINT}).",
            status.as_u16()
        ));
    }
    response.text().await.map_err(|e| {
        format!("WebSearch: SearXNG at {base} sent a body that could not be read ({e}).")
    })
}

/// Without the `webfetch` feature there is no HTTP client: the search cannot run, and it says so.
#[cfg(not(feature = "webfetch"))]
async fn query_server(_url: &str, base: &str) -> Result<String, String> {
    Err(format!(
        "WebSearch: network search is not built (enable the `webfetch` feature) — SearXNG at {base} \
         was not queried."
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "ws".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
        }
    }

    const BODY: &str = r#"{
        "query": "rust release",
        "results": [
            {"title": "Rust releases", "url": "https://blog.rust-lang.org/releases", "content": "Release notes for Rust."},
            {"title": "Docs mirror", "url": "https://docs.example.com/rust", "content": "A mirror."},
            {"title": "Blocked", "url": "https://spam.example.net/x", "content": "should be filtered"},
            {"title": "No url", "content": "dropped: a hit without a URL is not usable"}
        ]
    }"#;

    #[test]
    fn schema_pins_the_captured_shape() {
        let s = WebSearch::with_env(&DescriptionEnv::captured()).schema();
        assert_eq!(s["required"], json!(["query"]));
        assert_eq!(s["properties"]["query"]["minLength"], 2);
        assert_eq!(s["additionalProperties"], false);
        assert!(s["properties"]["allowed_domains"].is_object());
        assert!(s["properties"]["blocked_domains"].is_object());
    }

    #[test]
    fn the_query_is_percent_encoded_into_the_json_api_url() {
        assert_eq!(
            search_url("http://localhost:8484/", "rust release notes"),
            "http://localhost:8484/search?q=rust%20release%20notes&format=json"
        );
        assert_eq!(
            search_url_with_categories("http://localhost:8484", "rust release notes", "general,web"),
            "http://localhost:8484/search?q=rust%20release%20notes&format=json&categories=general,web"
        );
        assert_eq!(percent_encode("a+b&c=d/é"), "a%2Bb%26c%3Dd%2F%C3%A9");
    }

    #[test]
    fn parsing_keeps_title_url_and_snippet_and_drops_urlless_hits() {
        let parsed = parse_payload(BODY).expect("the JSON API shape parses");
        assert!(parsed.unresponsive.is_empty(), "no engine refused here");
        let hits = parsed.hits;
        assert_eq!(hits.len(), 3);
        assert_eq!(hits[0].title, "Rust releases");
        assert_eq!(hits[0].url, "https://blog.rust-lang.org/releases");
        assert_eq!(hits[0].snippet, "Release notes for Rust.");
        assert!(parse_payload("not json").is_err());
        assert!(parse_payload(r#"{"nope": []}"#).is_err());
    }

    #[test]
    fn an_empty_answer_keeps_the_engines_that_refused() {
        let body = r#"{"results": [],
            "unresponsive_engines": [["duckduckgo", "CAPTCHA"], ["brave", "too many requests"], ["lonely"]]}"#;
        let parsed = parse_payload(body).expect("the empty shape parses");
        assert!(parsed.hits.is_empty());
        assert_eq!(
            parsed.unresponsive,
            vec![
                "duckduckgo (CAPTCHA)".to_string(),
                "brave (too many requests)".to_string(),
                "lonely".to_string(),
            ],
            "a row with no reason still names the engine"
        );
    }

    #[test]
    fn domain_filters_include_subdomains_and_blocked_wins() {
        let hits = parse_payload(BODY).unwrap().hits;
        let kept = filter_hits(hits.clone(), &["example.com".into()], &[]);
        assert_eq!(kept.len(), 1, "only the example.com mirror: {kept:?}");
        assert_eq!(kept[0].title, "Docs mirror");

        let blocked = filter_hits(hits.clone(), &[], &["example.net".into()]);
        assert_eq!(blocked.len(), 2);
        assert!(blocked.iter().all(|h| !h.url.contains("example.net")));

        let both = filter_hits(
            hits.clone(),
            &["example.com".into()],
            &["docs.example.com".into()],
        );
        assert!(both.is_empty(), "blocked-domain wins over allowed");

        let capped = filter_hits(
            (0..MAX_RESULTS + 5)
                .map(|i| Hit {
                    title: format!("t{i}"),
                    url: format!("https://site{i}.example"),
                    snippet: String::new(),
                })
                .collect(),
            &[],
            &[],
        );
        assert_eq!(capped.len(), MAX_RESULTS, "the result count is capped");
    }

    #[test]
    fn an_empty_result_set_names_the_filters_that_emptied_it() {
        let quiet = Empty {
            unresponsive: Vec::new(),
            retried: false,
        };
        let none = render("rust", &[], &[], &[], &quiet);
        assert_eq!(none, "No results for `rust`.");
        let filtered = render(
            "rust",
            &[],
            &["example.com".into()],
            &["spam.io".into()],
            &quiet,
        );
        assert!(filtered.contains("No results for `rust` after domain filters"));
        assert!(filtered.contains("allowed: example.com"));
        assert!(filtered.contains("blocked: spam.io"));
    }

    #[test]
    fn a_still_empty_search_names_the_retry_and_the_dead_engines() {
        let empty = Empty {
            unresponsive: vec!["duckduckgo (CAPTCHA)".to_string()],
            retried: true,
        };
        let out = render("rust", &[], &[], &[], &empty);
        assert!(out.starts_with("No results for `rust`."), "{out}");
        assert!(
            out.contains("Also retried with `categories=general,web`."),
            "the retry is not hidden: {out}"
        );
        assert!(
            out.contains("unresponsive engines: duckduckgo (CAPTCHA)."),
            "a 200 with every engine dead is not a bare no-results: {out}"
        );
        assert_eq!(
            out.matches("unresponsive engines:").count(),
            1,
            "one clause, not one per engine: {out}"
        );
    }

    #[tokio::test]
    async fn missing_or_tiny_query_is_an_error() {
        let tool = WebSearch::with_env(&DescriptionEnv::captured());
        assert!(matches!(
            tool.call(json!({}), &ctx()).await,
            Outcome::Error { .. }
        ));
        assert!(matches!(
            tool.call(json!({ "query": "x" }), &ctx()).await,
            Outcome::Error { .. }
        ));
    }

    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn the_stub_searxng_answers_and_the_request_is_the_json_api() {
        let (base, request) = serve_once(200, BODY);
        let tool = WebSearch::with_env(&DescriptionEnv::captured()).with_endpoint(base);
        let out = tool
            .call(
                json!({
                    "query": "rust release",
                    "allowed_domains": ["rust-lang.org"],
                }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                let data = data.expect("the structured payload");
                assert!(content.contains("1 result(s) for `rust release`"));
                assert!(content.contains("Rust releases"));
                assert!(content.contains("https://blog.rust-lang.org/releases"));
                assert!(
                    !content.contains("Docs mirror"),
                    "allowed-domain filter applied"
                );
                assert_eq!(data["count"], 1);
                assert_eq!(
                    data["results"][0]["url"],
                    "https://blog.rust-lang.org/releases"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        let line = request.join().expect("the stub thread finished");
        let first = line.lines().next().unwrap_or_default();
        assert!(
            first.starts_with("GET /search?q=rust%20release&format=json "),
            "the tool queried the JSON API: {first:?}"
        );
    }

    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_non_2xx_answer_names_the_url_the_code_and_the_setting() {
        let (base, _request) = serve_once(503, "service unavailable");
        let tool = WebSearch::with_env(&DescriptionEnv::captured()).with_endpoint(base.clone());
        match tool.call(json!({ "query": "rust" }), &ctx()).await {
            Outcome::Error { message } => {
                assert!(message.contains("HTTP 503"), "{message}");
                assert!(message.contains(&base), "names the URL: {message}");
                assert!(message.contains(SETTING), "names the setting: {message}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn an_unreachable_instance_is_a_named_error_not_an_empty_answer() {
        // Bind, learn the port, drop the listener: connecting to it is refused.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);
        let tool = WebSearch::with_env(&DescriptionEnv::captured()).with_endpoint(base.clone());
        match tool.call(json!({ "query": "rust" }), &ctx()).await {
            Outcome::Error { message } => {
                assert!(
                    message.contains("could not reach SearXNG at"),
                    "clear failure: {message}"
                );
                assert!(message.contains(&base), "names the URL: {message}");
                assert!(message.contains(SETTING), "names the setting: {message}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    /// A one-shot HTTP stub: `status` with `body`, returning the request line to the test.
    #[cfg(feature = "webfetch")]
    fn serve_once(status: u16, body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let (base, handle) = serve_seq(vec![(status, body)]);
        (
            base,
            std::thread::spawn(move || {
                handle
                    .join()
                    .expect("the stub thread finished")
                    .into_iter()
                    .next()
                    .unwrap_or_default()
            }),
        )
    }

    /// A stub answering `bodies` in order, one connection each; returns every request line.
    #[cfg(feature = "webfetch")]
    fn serve_seq(
        bodies: Vec<(u16, &'static str)>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind the stub");
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut requests = Vec::new();
            for (status, body) in bodies {
                let (mut socket, _) = listener.accept().expect("the stub accepts a call");
                let mut buf = [0u8; 4096];
                let read = socket.read(&mut buf).unwrap_or(0);
                requests.push(String::from_utf8_lossy(&buf[..read]).to_string());
                let response = format!(
                    "HTTP/1.1 {status} STUB\r\ncontent-type: application/json\r\ncontent-length: \
                     {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .expect("the stub writes");
                socket.flush().ok();
            }
            requests
        });
        (base, handle)
    }

    /// The default categories answered 200 with nothing, and said which engines refused.
    #[cfg(feature = "webfetch")]
    const EMPTY_BODY: &str = r#"{
        "query": "rust release",
        "results": [],
        "unresponsive_engines": [["duckduckgo", "CAPTCHA"]]
    }"#;

    /// A single empty answer costs one retry against the fallback categories, and the retry's
    /// hits are what the model gets — no "no results" reaches it while an answer was obtainable.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn an_empty_default_set_retries_the_fallback_categories() {
        let (base, requests) = serve_seq(vec![(200, EMPTY_BODY), (200, BODY)]);
        let tool = WebSearch::with_env(&DescriptionEnv::captured()).with_endpoint(base);
        match tool.call(json!({ "query": "rust release" }), &ctx()).await {
            Outcome::Ok { content, data } => {
                assert!(
                    content.contains("result(s) for `rust release`"),
                    "{content}"
                );
                assert!(
                    !content.contains("Also retried"),
                    "the retry answered, so it is not the reported outcome: {content}"
                );
                assert_eq!(data.expect("payload")["count"], 3);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        let lines = requests.join().expect("the stub thread finished");
        assert_eq!(lines.len(), 2, "exactly one retry: {lines:?}");
        assert!(
            lines[0].starts_with("GET /search?q=rust%20release&format=json "),
            "the first request is the default categories: {:?}",
            lines[0]
        );
        assert!(
            lines[1]
                .starts_with("GET /search?q=rust%20release&format=json&categories=general,web "),
            "the retry names the fallback categories: {:?}",
            lines[1]
        );
    }

    /// Two empty answers: the model is told both that a retry happened and which engines refused,
    /// so a fully degraded instance never reads as a plain "nothing found".
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn two_empty_answers_name_the_retry_and_the_dead_engine() {
        let (base, requests) = serve_seq(vec![(200, EMPTY_BODY), (200, EMPTY_BODY)]);
        let tool = WebSearch::with_env(&DescriptionEnv::captured()).with_endpoint(base);
        match tool.call(json!({ "query": "rust release" }), &ctx()).await {
            Outcome::Ok { content, data } => {
                assert!(
                    content.contains("No results for `rust release`."),
                    "{content}"
                );
                assert!(
                    content.contains("Also retried with `categories=general,web`."),
                    "the retry is reported: {content}"
                );
                assert!(
                    content.contains("unresponsive engines: duckduckgo (CAPTCHA)."),
                    "the dead engine is named: {content}"
                );
                assert_eq!(data.expect("payload")["count"], 0);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
        assert_eq!(
            requests.join().expect("the stub thread finished").len(),
            2,
            "one retry, not a loop"
        );
    }
}
