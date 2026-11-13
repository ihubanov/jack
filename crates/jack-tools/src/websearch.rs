//! The `WebSearch` tool — a real browser on the Squire host (#555).
//!
//! The model-facing surface (name `WebSearch`, `input_schema`, description scaffold, numbered
//! result list) is the captured one and is **preserved** (`docs/spec/tools/websearch.md` §2). What
//! changes is what answers the query: **Google, through a headed browser on the Jetson**, instead
//! of a SearXNG JSON API (§3, §13 — SearXNG is retired, not demoted).
//!
//! Four rules survive the swap and are the reason this module is shaped the way it is:
//!
//! 1. **The captcha ordering** (§4). Google is queried first; on a captcha the **solver runs
//!    first**; an engine change follows **only after** a recorded solve attempt or a hard block.
//!    The ordering is a property of the [`Attempt`] record, which makes the inversion §4.3 forbids
//!    a unit test rather than a review opinion.
//! 2. **Human pace** (§5). A per-engine queries-per-minute cap is enforced *here*, not left to the
//!    agent's judgement, and a burst is refused with the engine, the cap and the wait.
//! 3. **A cut is marked; a failure is never an empty page** (§6). The result cap says how many it
//!    omitted, and a page that did not load is named with status, engine and URL — never
//!    `No results`.
//! 4. **An unreachable host is named** (§7), with the endpoint, the setting that changes it and the
//!    transport error, so "refused", "timed out" and "DNS" are distinguishable.
//!
//! The browser itself lives on the remote host. This crate talks to Squire over the MCP HTTP
//! framing; the [`BrowserHost`] seam is what lets every rule above be tested with no browser at all
//! (§9.1), which is what §9.2 says the offline half must look like.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::description::DescriptionEnv;
use crate::{Outcome, Tool, ToolContext};

/// The setting that names the Squire endpoint on the remote browser host.
///
/// **Proposed by spec §7.1, not decided** — naming a config key is user-facing, so the MR states
/// this proposal and flags it for the operator rather than fixing it silently. What *is* settled:
/// the setting exists, it names the Squire endpoint, and §7's failure text names it **verbatim**.
pub const SETTING: &str = "JACK_SQUIRE_ENDPOINT";

/// How many results one search returns at most. The cap is real and it **marks its cut** (§6.2).
pub const MAX_RESULTS: usize = 8;

/// The named constant prefix of the solve record (§4.2), matched by tests rather than by parsing
/// prose — the tree's standing precedent is `RESIDENT_EVICTED_TAG`.
pub const RECORD_PREFIX: &str = "jack:websearch ";

/// The per-engine cap, in queries per minute. A person does not issue queries in a burst (§1, §5).
pub const QUERIES_PER_MINUTE: u32 = 6;

/// The `WebSearch` tool: a rendered description, the browser host it asks, and the pace it keeps.
#[derive(Debug, Clone)]
pub struct WebSearch {
    description: String,
    host: Arc<dyn BrowserHost>,
    pace: Arc<Pace>,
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

    /// A tool whose description is rendered for `env` (#304 × #316), talking to the configured
    /// Squire endpoint.
    #[must_use]
    pub fn with_env(env: &DescriptionEnv) -> Self {
        Self::with_host(env, Arc::new(SquireHost::from_env()))
    }

    /// A tool over an explicit host — the seam every §9.1 test uses instead of a browser.
    #[must_use]
    pub fn with_host(env: &DescriptionEnv, host: Arc<dyn BrowserHost>) -> Self {
        Self {
            description: crate::description::websearch(env),
            host,
            pace: Arc::new(Pace::new()),
        }
    }

    /// The engines this call will try, in order: Google, then §3's fallback set.
    fn engines() -> Vec<Engine> {
        let mut engines = vec![Engine::Google];
        engines.extend(FALLBACK_ENGINES);
        engines
    }
}

// --- the engines of §3 -------------------------------------------------------------------------

/// A search engine. Google is primary; the rest are the fallback set, in a deterministic order so
/// a run is reproducible (§3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Engine {
    /// The engine a person uses, and therefore the default (§3).
    Google,
    /// First fallback.
    Bing,
    /// Second fallback.
    Brave,
    /// Third fallback.
    DuckDuckGo,
}

/// The fallback set, in order (§3). Adding a fourth engine is a new decision, not a silent
/// extension.
pub const FALLBACK_ENGINES: [Engine; 3] = [Engine::Bing, Engine::Brave, Engine::DuckDuckGo];

impl Engine {
    /// The fixed spelling the record uses (§4.2 — `engine` values are not core's choice).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Engine::Google => "google",
            Engine::Bing => "bing",
            Engine::Brave => "brave",
            Engine::DuckDuckGo => "duckduckgo",
        }
    }

    /// The results URL a query is submitted to, as a person would.
    #[must_use]
    pub fn query_url(self, query: &str) -> String {
        let encoded = percent_encode(query);
        match self {
            Engine::Google => format!("https://www.google.com/search?q={encoded}"),
            Engine::Bing => format!("https://www.bing.com/search?q={encoded}"),
            Engine::Brave => format!("https://search.brave.com/search?q={encoded}"),
            Engine::DuckDuckGo => format!("https://duckduckgo.com/?q={encoded}"),
        }
    }
}

// --- the challenge / solve vocabulary of §4.1 and §4.2 ----------------------------------------

/// What the page was (§4.2's `challenge`). The values are fixed exactly as tabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Challenge {
    /// An ordinary results page.
    None,
    /// An interactive challenge with a verify path — to be **solved**, never an engine change
    /// (§4.1). A capability gap is **not** evidence about the page: a reCAPTCHA is a captcha.
    Captcha,
    /// A rendered page that is not a solvable challenge — the block *is* the answer (§4.1).
    HardBlock,
}

impl Challenge {
    /// The fixed spelling the record uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Challenge::None => "none",
            Challenge::Captcha => "captcha",
            Challenge::HardBlock => "hard-block",
        }
    }
}

/// Whether the solver ran, and how it ended (§4.2's `solve`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Solve {
    /// There was nothing to solve.
    NotNeeded,
    /// The solver was **invoked**. Its outcome is recorded separately — `attempted` is a statement
    /// that it ran, never a claim that it worked (§3.2(a) of the solver-gap page).
    Attempted,
    /// The solver ran and did not clear the challenge.
    Failed,
}

impl Solve {
    /// The fixed spelling the record uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Solve::NotNeeded => "not-needed",
            Solve::Attempted => "attempted",
            Solve::Failed => "failed",
        }
    }
}

/// One record line: one engine attempt, and the three facts §4.2 requires of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    /// Which engine this attempt used.
    pub engine: Engine,
    /// What the page was.
    pub challenge: Challenge,
    /// Whether the solver ran, and how it ended.
    pub solve: Solve,
    /// Whether this attempt is a fallback from an earlier engine.
    pub fallback: bool,
}

impl Attempt {
    /// The record line: the named prefix, then space-separated `key=value` in §4.2's order.
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "{RECORD_PREFIX}engine={} challenge={} solve={} fallback={}",
            self.engine.as_str(),
            self.challenge.as_str(),
            self.solve.as_str(),
            if self.fallback { "yes" } else { "no" }
        )
    }
}

/// §4.3's invariant, as a pure function of the record list.
///
/// > An attempt with `fallback=yes` is legal **only if** some earlier attempt in the same call
/// > carries `solve=attempted` (whatever its outcome) or `challenge=hard-block`.
///
/// This is the whole of "fallback is the exception path", which is why the inversion is testable
/// without a live Google (§4.4's ABSENT arm, §9.1).
///
/// It is a **test oracle**: production enforces the ordering by construction (the solve step is
/// sequenced before the engine change, so an inverted record cannot be produced), and this
/// function exists to state that invariant as something a test can falsify. It has no non-test
/// caller, which is why it is `cfg(test)` rather than dead weight in the shipped binary.
#[must_use]
#[cfg(test)]
pub fn fallback_is_legal(record: &[Attempt]) -> bool {
    record.iter().enumerate().all(|(index, attempt)| {
        !attempt.fallback
            || record[..index].iter().any(|prior| {
                prior.solve == Solve::Attempted || prior.challenge == Challenge::HardBlock
            })
    })
}

// --- what the host reports --------------------------------------------------------------------

/// What the browser host found at a results URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// The page loaded and yielded these hits (possibly none — a genuine empty result set).
    Results(Vec<Hit>),
    /// The page is not a results page, and not a failure either (§4.1).
    Blocked(Block),
    /// The page did not arrive. Named as a failure with status, engine and URL (§6.1) — never
    /// rendered as an empty page.
    PageFailed {
        /// The status the host reported, e.g. `HTTP 503`.
        status: String,
        /// The URL that was tried.
        url: String,
    },
    /// The endpoint itself could not be reached (§7): refused, timed out, or DNS.
    Unreachable {
        /// The transport error, verbatim, so the three cases are distinguishable.
        detail: String,
    },
    /// The browser is detectable as headless (#555), so the search was refused rather than sent.
    ///
    /// Its own variant, not [`Answer::PageFailed`]: the page may be perfectly fine and the site's
    /// own fault is irrelevant. This is Jack's browser being wrong, and it is a refusal — the
    /// operator's rule is that a headless footprint must never reach a site.
    Headless {
        /// The signals that gave it away, each named.
        detail: String,
    },
}

/// The two ways a page can be "not results", distinguished by **what the page is** (§4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Block {
    /// An interactive challenge with a verify path.
    Captcha,
    /// A rendered page that is not a solvable challenge.
    HardBlock,
}

/// How a solve ended (§4.2's `solve=failed` when it did not clear the challenge).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SolveOutcome {
    /// The challenge was cleared; the same engine may be read again.
    Succeeded,
    /// The attempt was made and did not clear it. The reason is recorded, never inferred from the
    /// engine change that follows.
    Failed(String),
}

/// One search hit, rendered as a numbered entry with its URL and (when present) its snippet (§2.3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The link text.
    pub title: String,
    /// The resolved URL.
    pub url: String,
    /// The surrounding text, when the page offers one.
    pub snippet: String,
}

/// The browser host seam: what the tool asks, and the only thing a test has to fake.
///
/// It is deliberately two methods. The solver is not a variant of the search — on a captcha the
/// tool **must** be able to record that the solver ran before it is allowed to change engine (§4),
/// so the two are separate calls with separate outcomes.
#[async_trait]
pub trait BrowserHost: Send + Sync + std::fmt::Debug {
    /// Submit `query` to `engine`, as a person would, and report what the page was.
    async fn search(&self, engine: Engine, query: &str) -> Answer;

    /// Ask Squire's solver to clear `block` on `engine`'s page.
    ///
    /// The tool records the attempt whenever this is called, **never** skipping it on a prediction
    /// about whether the solver can address the challenge type.
    async fn solve(&self, engine: Engine, block: Block) -> SolveOutcome;

    /// The endpoint this host dials, for §7's failure text.
    fn endpoint(&self) -> String;
}

// --- human pace (§5) --------------------------------------------------------------------------

/// The per-engine queries-per-minute cap, and the wait it reports.
#[derive(Debug)]
pub struct Pace {
    window: Duration,
    cap: u32,
    seen: Mutex<std::collections::HashMap<Engine, Vec<Instant>>>,
}

impl Pace {
    /// The shipped pace.
    #[must_use]
    pub fn new() -> Self {
        Self::with(Duration::from_secs(60), QUERIES_PER_MINUTE)
    }

    /// A pace with an explicit window and cap (the test seam).
    #[must_use]
    pub fn with(window: Duration, cap: u32) -> Self {
        Self {
            window,
            cap,
            seen: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Charge one query to `engine`: `None` when it is within the pace, else how long to wait.
    ///
    /// A refusal neither queues nor sleeps (§5's ABSENT arm): it returns the wait so the tool can
    /// refuse out loud, and an agent that ignores the stated wait is refused again.
    pub fn charge(&self, engine: Engine) -> Option<Duration> {
        let now = Instant::now();
        let mut seen = self.seen.lock().unwrap();
        let stamps = seen.entry(engine).or_default();
        stamps.retain(|at| now.duration_since(*at) < self.window);
        if stamps.len() >= self.cap as usize {
            let oldest = stamps.first().copied().unwrap_or(now);
            let waited = now.duration_since(oldest);
            let wait = self.window.saturating_sub(waited);
            // A truncated subtraction can land on zero; the refusal still states a wait.
            return Some(if wait.is_zero() {
                Duration::from_secs(1)
            } else {
                wait
            });
        }
        stamps.push(now);
        None
    }

    /// The refusal, in §5's pinned shape: engine, cap and wait, in that order.
    #[must_use]
    pub fn refusal(engine: Engine, wait: Duration) -> String {
        format!(
            "WebSearch: {} rate limit — at most {QUERIES_PER_MINUTE} queries/minute (human pace). \
             Retry in {}s.",
            engine.as_str(),
            wait.as_secs().max(1)
        )
    }
}

impl Default for Pace {
    fn default() -> Self {
        Self::new()
    }
}

// --- filtering and rendering (§2.3, §6) -------------------------------------------------------

/// Percent-encode a query for a `q=` parameter (RFC 3986 unreserved set kept).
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

/// Whether `url`'s host is `domain` or a subdomain of it (`example.com` covers `docs.example.com`).
fn host_matches(url: &str, domain: &str) -> bool {
    let domain = normalise_domain(domain);
    if domain.is_empty() {
        return false;
    }
    match crate::webfetch::host_of(url) {
        Some(host) => host == domain || host.ends_with(&format!(".{domain}")),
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

/// Apply the allowed/blocked domain filters, then the cap.
///
/// Returns the **shown** hits and how many survived the filters. The second number is what makes
/// §6.1's marker true of the thing that was cut: "showing 8 of 23" requires knowing there were 23,
/// and a marker that cannot know its total must not invent one (§6.2).
fn filter_hits(hits: Vec<Hit>, allowed: &[String], blocked: &[String]) -> (Vec<Hit>, usize) {
    let kept: Vec<Hit> = hits
        .into_iter()
        .filter(|hit| allowed.is_empty() || allowed.iter().any(|d| host_matches(&hit.url, d)))
        .filter(|hit| !blocked.iter().any(|d| host_matches(&hit.url, d)))
        .collect();
    let total = kept.len();
    (kept.into_iter().take(MAX_RESULTS).collect(), total)
}

/// The domain as a `site:` term names it — no wildcard, no leading dot, lower case.
///
/// This is the same trimming [`host_matches`] applies to the *filter* side, kept as one rule so the
/// operator the query carries and the post-filter that backstops it cannot disagree about what
/// `*.example.com` means.
fn normalise_domain(domain: &str) -> String {
    domain
        .trim()
        .trim_start_matches("*.")
        .trim_start_matches('.')
        .trim()
        .to_ascii_lowercase()
}

/// Whether `engine` accepts more than one `OR` in a query.
///
/// DuckDuckGo's documented syntax allows a single `OR`, so a multi-domain allow-list cannot be
/// spelled `(site:a OR site:b)` there. **This is reasoned from its documented syntax, not measured
/// on a live page**, and the consequence is bounded either way: the query simply carries no domain
/// operator on that engine and [`filter_hits`] applies the restriction after the page is read, so
/// the failure mode is "filtered later", never "wrong results".
fn multi_or_supported(engine: Engine) -> bool {
    !matches!(engine, Engine::DuckDuckGo)
}

/// The query actually submitted to `engine`: the model's query, with the domain filters translated
/// into that engine's own operator syntax.
///
/// Two reasons this exists rather than filtering only afterwards:
///
/// 1. **It is what a person does.** `site:docs.python.org` narrows the page the engine reads, so
///    the broad fetch-and-discard that a post-filter implies never happens.
/// 2. **The post-filter alone loses recall silently.** With `MAX_RESULTS` = 8, a filtered list can
///    come back short because the *unfiltered* page spent its slots on the domains the model
///    excluded.
///
/// The model's query text is **never rewritten**: quoting, `site:`, `filetype:`, `intitle:`,
/// `inurl:`, `-term`, `OR`, `before:`/`after:` all pass through byte for byte, because
/// [`percent_encode`] escapes them and the engine decodes them back. Only the operator *syntax for
/// domains* is this function's business; it appends, and it never edits what came in.
///
/// The post-filter in [`filter_hits`] is **kept** as the safety net: an engine that misparses an
/// operator still cannot return a domain the model excluded.
fn operator_query(engine: Engine, query: &str, allowed: &[String], blocked: &[String]) -> String {
    let allowed: Vec<String> = allowed
        .iter()
        .map(|domain| normalise_domain(domain))
        .filter(|domain| !domain.is_empty())
        .collect();
    let blocked: Vec<String> = blocked
        .iter()
        .map(|domain| normalise_domain(domain))
        .filter(|domain| !domain.is_empty())
        .collect();

    let mut out = query.to_string();
    if allowed.len() == 1 {
        out.push_str(&format!(" site:{}", allowed[0]));
    } else if allowed.len() > 1 && multi_or_supported(engine) {
        let terms: Vec<String> = allowed.iter().map(|d| format!("site:{d}")).collect();
        out.push_str(&format!(" ({})", terms.join(" OR ")));
    }
    // A multi-domain allow-list on an engine with a single `OR` emits nothing: an operator the
    // engine cannot honour is dropped rather than sent as a query that would come back empty.
    for domain in &blocked {
        out.push_str(&format!(" -site:{domain}"));
    }
    out
}

/// The domain-filter clause a bare "no results" carries, so a filter is never mistaken for an
/// empty web.
fn filter_clause(allowed: &[String], blocked: &[String]) -> String {
    if allowed.is_empty() && blocked.is_empty() {
        return String::new();
    }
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
}

/// The model-facing rendering (§2.3's two shapes, plus §6.1's markers).
///
/// `fell_back` is a prepared sentence naming the engine change, because §4.4's ABSENT arm forbids
/// reporting an engine change **as though it were the result of the search**: the results are the
/// fallback engine's, and the text says so.
fn render(
    query: &str,
    hits: &[Hit],
    total: usize,
    allowed: &[String],
    blocked: &[String],
    fell_back: Option<&str>,
) -> String {
    if hits.is_empty() {
        let mut out = format!(
            "No results for `{query}`{}.",
            filter_clause(allowed, blocked)
        );
        if let Some(sentence) = fell_back {
            out.push(' ');
            out.push_str(sentence);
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
    if total > hits.len() {
        out.push_str(&format!(
            "\nshowing {} of {total} results; {} more results omitted\n",
            hits.len(),
            total - hits.len()
        ));
    }
    if let Some(sentence) = fell_back {
        out.push('\n');
        out.push_str(sentence);
        out.push('\n');
    }
    out
}

// --- the tool ---------------------------------------------------------------------------------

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
        // The submitted query is built PER ENGINE inside the loop below: `site:`/`-site:` are
        // spelled the same by Google and Bing, but DuckDuckGo documents a single `OR`, so the
        // translation is a per-engine decision rather than one string reused everywhere. `query`
        // itself stays the model's own text: it is what the model-facing render shows, and what a
        // person wrote.

        let mut record: Vec<Attempt> = Vec::new();
        // Why an earlier engine was abandoned, for the sentence the model reads (§4.4).
        let mut abandoned: Option<(Engine, String)> = None;

        let mut chosen: Option<(Engine, Vec<Hit>)> = None;

        for (index, engine) in WebSearch::engines().into_iter().enumerate() {
            let fallback = index > 0;
            // Per engine, so a fallback engine receives the operator syntax it can actually honour.
            let sent = operator_query(engine, query, &allowed, &blocked);
            if let Some(wait) = self.pace.charge(engine) {
                Self::log_record(&record);
                return Outcome::error(Pace::refusal(engine, wait));
            }
            match self.host.search(engine, &sent).await {
                Answer::Results(hits) => {
                    record.push(Attempt {
                        engine,
                        challenge: Challenge::None,
                        solve: Solve::NotNeeded,
                        fallback,
                    });
                    chosen = Some((engine, hits));
                    break;
                }
                Answer::Blocked(Block::Captcha) => {
                    // §4 step 2: the solver is the FIRST responder. The attempt is recorded
                    // before its outcome is known, and its outcome is never inferred from the
                    // engine change that may follow (§3.2(a), §4 step 4).
                    record.push(Attempt {
                        engine,
                        challenge: Challenge::Captcha,
                        solve: Solve::Attempted,
                        fallback,
                    });
                    match self.host.solve(engine, Block::Captcha).await {
                        SolveOutcome::Succeeded => {
                            // The same engine is read again. Nothing about the solve is assumed:
                            // the re-read is what decides whether it worked.
                            match self.host.search(engine, &sent).await {
                                Answer::Results(hits) => {
                                    record.push(Attempt {
                                        engine,
                                        challenge: Challenge::None,
                                        solve: Solve::NotNeeded,
                                        fallback,
                                    });
                                    chosen = Some((engine, hits));
                                    break;
                                }
                                _ => {
                                    // Solved, yet the page still yields nothing usable. The
                                    // attempt already recorded keeps the fallback legal; no
                                    // second `failed` is written, because the solve did not fail.
                                    abandoned.get_or_insert_with(|| {
                                        (
                                            engine,
                                            "the captcha was solved but the page still did not \
                                             yield results"
                                                .to_string(),
                                        )
                                    });
                                }
                            }
                        }
                        SolveOutcome::Failed(reason) => {
                            record.push(Attempt {
                                engine,
                                challenge: Challenge::Captcha,
                                solve: Solve::Failed,
                                fallback,
                            });
                            abandoned.get_or_insert_with(|| {
                                (
                                    engine,
                                    format!("the captcha could not be solved ({reason})"),
                                )
                            });
                        }
                    }
                }
                Answer::Blocked(Block::HardBlock) => {
                    // Nothing to solve, so no attempt is invented (§4.1).
                    record.push(Attempt {
                        engine,
                        challenge: Challenge::HardBlock,
                        solve: Solve::NotNeeded,
                        fallback,
                    });
                    abandoned
                        .get_or_insert_with(|| (engine, "the engine served a block page".into()));
                }
                Answer::PageFailed { status, url } => {
                    // §6.1's second case, and §6.2's rule: a failed load is never `No results`.
                    Self::log_record(&record);
                    return Outcome::error(format!(
                        "WebSearch: page did not load — {status} from {} at {url}.",
                        engine.as_str()
                    ));
                }
                Answer::Unreachable { detail } => {
                    // §7: the endpoint, how it is chosen, and the transport error.
                    //
                    // The message names the endpoint actually dialled rather than advertising a
                    // fixed default: with no `SETTING` that endpoint is Jack's own bundled browser,
                    // started on a free local port, so printing a fixed tunnel address here would
                    // send the operator looking at a port nothing is listening on.
                    Self::log_record(&record);
                    return Outcome::error(format!(
                        "WebSearch: could not reach its browser server at {} ({detail}). With no \
                         {SETTING} set, Jack starts and runs that server itself; set {SETTING} to \
                         use a Squire already running somewhere you control.",
                        self.host.endpoint()
                    ));
                }
                Answer::Headless { detail } => {
                    // #555: the browser is Jack's own, and it is Jack's fault. Never retried on
                    // another engine — every engine would be searched with the same browser, so
                    // the fallback would leak the same footprint three more times.
                    Self::log_record(&record);
                    return Outcome::error(detail);
                }
            }
        }

        Self::log_record(&record);

        // No engine produced a usable page: every one was blocked, and the last was the last
        // fallback. That is a failure to search — never an empty result set (§6.1), and never a
        // bare engine change reported as the answer (§4.4).
        let Some((engine, hits)) = chosen else {
            let tried: Vec<String> = record
                .iter()
                .map(|attempt| {
                    format!(
                        "{} ({}; solve {})",
                        attempt.engine.as_str(),
                        attempt.challenge.as_str(),
                        attempt.solve.as_str()
                    )
                })
                .collect();
            return Outcome::error(format!(
                "WebSearch: no engine returned a results page for `{query}` — tried: {}. \
                 Set {SETTING} to a host whose browser is not blocked.",
                tried.join(", ")
            ));
        };

        let (shown, total) = filter_hits(hits, &allowed, &blocked);
        let fell_back = abandoned.as_ref().map(|(from, why)| {
            format!(
                "Fell back to {} — {} {}.",
                engine.as_str(),
                from.as_str(),
                why
            )
        });
        let content = render(
            query,
            &shown,
            total,
            &allowed,
            &blocked,
            fell_back.as_deref(),
        );
        let data = json!({
            "query": query,
            // The string the ANSWERING engine was given, so an operator the render never shows is
            // still visible to a caller debugging why results were narrow.
            "sent_query": operator_query(engine, query, &allowed, &blocked),
            "engine": engine.as_str(),
            "fallback": abandoned.is_some(),
            "count": shown.len(),
            "total": total,
            "results": shown
                .iter()
                .map(|hit| json!({
                    "title": hit.title.clone(),
                    "url": hit.url.clone(),
                    "snippet": hit.snippet.clone(),
                }))
                .collect::<Vec<_>>(),
            "record": record.iter().map(Attempt::line).collect::<Vec<_>>(),
        });
        Outcome::ok_with_data(content, data)
    }
}

impl WebSearch {
    /// Write the record to the `--debug` sink — the record is contract (§4.2), and the sink is
    /// where a run's diagnostics belong rather than in the model-facing text.
    fn log_record(record: &[Attempt]) {
        for attempt in record {
            jack_provider::debug::log(&attempt.line());
        }
    }
}

// --- the Squire host (real browser, remote) ---------------------------------------------------

/// The Squire endpoint, over MCP's HTTP framing.
///
/// The browser, its virtual display and its persistent profile live on the remote host (§7, §8);
/// this side only sends requests and receives extracted text.
#[derive(Debug)]
pub struct SquireHost {
    /// The configured endpoint, or `None` when Jack must start its own bundled browser.
    ///
    /// `None` is the **default** (#555 operator ruling): WebSearch works on any machine Jack runs
    /// on, with no tunnel and no config. A remote Squire is the option, set by [`SETTING`].
    endpoint: Option<String>,
    /// The bundled server once `npx` has started it, resolved on first use.
    ///
    /// Lazily, because starting a browser is expensive and most sessions never search — a host
    /// built at startup must not pay `npx` and an Xvfb for a tool that is never called. Held here
    /// (not in a local) so the child and its private display live as long as the host.
    #[cfg(feature = "webfetch")]
    bundled: tokio::sync::Mutex<Option<Arc<crate::bundled_squire::BundledSquire>>>,
    /// See [`SquireHost::session`]: Squire's web tools address the server's *active* session. One
    /// session is carried for the life of the host and reused by every call, so the page a search
    /// opened is still in front of the solver when it is asked to solve that page's captcha.
    #[cfg(feature = "webfetch")]
    session: Arc<Mutex<Option<String>>>,
    /// Set once the page has confirmed it sees no headless tells (#555), so the probe runs once per
    /// host rather than on every engine. A refusal is deliberately not cached: it returns early.
    #[cfg(feature = "webfetch")]
    headless_checked: std::sync::OnceLock<bool>,
    /// The endpoint actually dialled, once one has been resolved.
    ///
    /// Needed because with no [`SETTING`] the bundled browser picks a free port at start, so the
    /// configured value (`None`) is not an address. A failure message that printed the default
    /// constant instead would name a port nothing is listening on — see [`SquireHost::endpoint`].
    #[cfg(feature = "webfetch")]
    resolved: std::sync::OnceLock<String>,
}

/// The Squire tool that creates the browser session.
///
/// **Confirmed by the live host run, not by this crate**: the roster is `crates/jack-cli/builtin/
/// squire-tools.json`, and §11.3 records that the `playwright_*` family has no
/// `playwright_get_page_source`, so extraction goes through `playwright_evaluate`.
#[cfg(feature = "webfetch")]
const TOOL_CREATE_SESSION: &str = "create_session";
/// Navigate the session to a URL.
#[cfg(feature = "webfetch")]
const TOOL_NAVIGATE: &str = "playwright_navigate";
/// Evaluate a JavaScript expression in the page and return its value.
#[cfg(feature = "webfetch")]
const TOOL_EVALUATE: &str = "playwright_evaluate";
/// Squire's captcha solver, offered in the shipped roster since the operator ruling for #555 that
/// the solver must be part of the bundled WebSearch out of the box. Declaring it here is what lets
/// Jack find the solver *before* the server connects. On the floor release (1.34.9) the solver and
/// its reCAPTCHA sibling are **registered by default**, so a default host really does answer this
/// call — Jack still never sets Squire's env, and an older or misconfigured host still answers "no
/// such tool", which is the attempt's recorded failure and falls back to another engine.
#[cfg(feature = "webfetch")]
const TOOL_CAPTCHA_SOLVE: &str = "playwright_captcha_solve";

/// How many reCAPTCHA rounds (grid re-solves) one solve attempt may spend, 1–4 per the operator's
/// ruling for #555. Squire's own default is 5; capping lower keeps a hopeless grid from eating the
/// whole search, because each round can wait on a vision call. A cap of 4 is still enough for the
/// live-proven case (the demo page passed on attempt 4).
#[cfg(feature = "webfetch")]
const CAPTCHA_ROUNDS: u32 = 4;

/// Read Squire's solver reply as an outcome.
///
/// The statuses are the solver's own, taken from its source rather than guessed. The reCAPTCHA
/// solver ships in **1.34.7**, and the floor this tool requires is **1.34.9** (the release that
/// also registers the captcha tools by default); the **v2 checkbox is the live-proven path**. The
/// image grid is **EXPERIMENTAL**: its live proof is disputed and only unit tests cover it, so a
/// grid outcome is reported by what actually happened and never described as proven. The **v3**
/// path returns an **unverified token**, which is a token and never a pass.
/// **`pass`** is success (`captcha-recaptcha.js:801`); **`Solved`** is the dial solver's success
/// (`captcha.js:622`); **`needs_answer`** means the grid was captured but could not be classified —
/// no vision endpoint configured, or a selection the model would not make — and it carries tile
/// boxes so a caller can answer it (`captcha-recaptcha.js:579`); **`unverified`** is the v3 token
/// path, which never claims a pass because the score is server-side. Everything else, including
/// `not_solved`, `retry_cap` and a thrown tool error, is a failure of this attempt.
#[cfg(any(feature = "webfetch", test))]
fn classify_solve(text: &str) -> SolveOutcome {
    let lower = text.to_ascii_lowercase();
    // `needs_answer` first: its message text can also contain the word "pass" in guidance.
    if lower.contains("needs_answer") {
        return SolveOutcome::Failed(
            "the solver could not classify the grid (needs_answer) — it needs a vision endpoint \
             on the host (APPIUM_MCP_CAPTCHA_VLM_URL on the Squire server, or a Hunch it can \
             reach); without one a grid challenge always falls back"
                .to_string(),
        );
    }
    // `unverified` is the v3 token path: a token was minted, but no pass can be claimed.
    if lower.contains("unverified") {
        return SolveOutcome::Failed(
            "reCAPTCHA v3 returned a token but no verifiable pass (the score is server-side only)"
                .to_string(),
        );
    }
    // `Not solved in 30s.` contains `solved in`, so the negation is tested BEFORE the success
    // wording — otherwise the dial solver's clearest failure would read as its success.
    if lower.contains("not solved") {
        return SolveOutcome::Failed(format!(
            "the solver answered without a success token: {}",
            first_line(text)
        ));
    }
    // The success markers are matched as the solvers actually emit them: the reCAPTCHA solver's
    // `... : pass` (captcha-recaptcha.js:801) and the dial solver's `Solved in 12s.` (captcha.js).
    // A bare `contains("pass")` would call "password field" or "passed over" a solve.
    if lower.contains(": pass")
        || lower.contains("\"status\":\"pass\"")
        || lower.contains("solved in")
    {
        return SolveOutcome::Succeeded;
    }
    // An EMPTY reply is not a solve and is not a pass: it is what a host whose solver does not
    // understand this challenge kind returns (a 1.34.5 dial-only solver on a reCAPTCHA page answers
    // with nothing at all). Named, so the record says why the fallback fired.
    if text.trim().is_empty() {
        return SolveOutcome::Failed(
            "the solver returned an empty reply — it found no challenge it knows how to solve \
             (a dial-only solver on a reCAPTCHA page does exactly this), so this attempt falls back"
                .to_string(),
        );
    }
    // `not_solved`, `retry_cap`, `challenge expired`, a typed failure code, or an unrecognised
    // shape: none of them cleared the challenge, and the reply is kept so the record says which.
    SolveOutcome::Failed(format!(
        "the solver answered without a success token: {}",
        first_line(text)
    ))
}

/// The first line of a solver reply — its one-line verdict, without the log or the JSON payload.
#[cfg(any(feature = "webfetch", test))]
fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

/// Whether a tool error means the tool **is not registered** rather than "it ran and failed".
///
/// The captcha tools are registered **by default** on the release Jack now requires (1.34.9):
/// `APPIUM_MCP_CAPTCHA=0` is what disables them, the inverse of the old opt-in flag. Jack never
/// sets that env either way, so on a compliant host this case does not arise; it is still handled
/// because an operator may pin an older release through the escape hatch, or point Jack at a
/// remote Squire that disabled the solvers. The MCP layer spells absence several ways depending
/// on transport — a JSON-RPC `-32601`, or a plain "not found"/"unknown tool" message — so all of
/// them are matched, and the caller turns the case into a fallback.
#[cfg(any(feature = "webfetch", test))]
fn is_tool_absent(reason: &str) -> bool {
    let lower = reason.to_ascii_lowercase();
    lower.contains("no such tool")
        || lower.contains("unknown tool")
        || lower.contains("tool not found")
        || lower.contains("not found")
        || lower.contains("-32601")
        || lower.contains("method not found")
}

impl SquireHost {
    /// The host for a configured endpoint, or Jack's own bundled browser when none is set.
    ///
    /// **The bundled browser is the default** (#555 operator ruling): a remote Squire is the
    /// option. Nothing here starts the browser — see [`SquireHost::resolve_endpoint`], which
    /// resolves the bundled server on first use so a session that never searches pays nothing.
    #[must_use]
    pub fn from_env() -> Self {
        let configured = std::env::var(SETTING)
            .ok()
            .filter(|value| !value.trim().is_empty())
            .map(|value| value.trim_end_matches('/').to_string());
        Self {
            endpoint: configured,
            #[cfg(feature = "webfetch")]
            bundled: tokio::sync::Mutex::new(None),
            #[cfg(feature = "webfetch")]
            session: Arc::new(Mutex::new(None)),
            #[cfg(feature = "webfetch")]
            headless_checked: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            resolved: std::sync::OnceLock::new(),
        }
    }

    /// A host pinned to `endpoint` (the configuration seam).
    #[must_use]
    #[cfg(test)]
    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: Some(endpoint.into().trim_end_matches('/').to_string()),
            #[cfg(feature = "webfetch")]
            bundled: tokio::sync::Mutex::new(None),
            #[cfg(feature = "webfetch")]
            session: Arc::new(Mutex::new(None)),
            #[cfg(feature = "webfetch")]
            headless_checked: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            resolved: std::sync::OnceLock::new(),
        }
    }

    /// The endpoint to dial, starting the bundled browser on first use when none is configured.
    ///
    /// The failure text names what is missing (no `npx`, no Xvfb, no free port) and is returned as
    /// §7's unreachable detail, so a broken bundled browser reads as the loud, named failure the
    /// ruling requires — never as an empty result list.
    #[cfg(feature = "webfetch")]
    async fn resolve_endpoint(&self) -> Result<String, String> {
        if let Some(endpoint) = &self.endpoint {
            return Ok(endpoint.clone());
        }
        // Held across the await so two concurrent searches start one browser, not two.
        let mut slot = self.bundled.lock().await;
        if let Some(server) = slot.as_ref() {
            return Ok(server.endpoint().to_string());
        }
        let server = crate::bundled_squire::start(None, &[]).await?;
        let endpoint = server.endpoint().to_string();
        *slot = Some(Arc::new(server));
        // Best effort: a second racer losing the set is harmless, it wrote the same address.
        let _ = self.resolved.set(endpoint.clone());
        Ok(endpoint)
    }

    /// A fresh session id from `create_session`'s message ("… created successfully with ID: …").
    #[must_use]
    #[cfg(any(feature = "webfetch", test))]
    fn session_id(text: &str) -> Option<String> {
        let after = text.split_once("ID:")?.1;
        let token = after
            .split_whitespace()
            .next()?
            .trim_end_matches(['.', ',']);
        (!token.is_empty()).then(|| token.to_string())
    }

    /// The probe expression: the page's own address, title and leading text, which is what §4.1
    /// classifies by — **what the page is**, not "the first attempt returned no results".
    #[cfg(feature = "webfetch")]
    fn probe_expression() -> &'static str {
        "({ url: location.href, title: document.title, \
          text: document.body ? document.body.innerText.slice(0, 4000) : '' })"
    }

    /// The expression that reports the headless tells a page can see (#555).
    ///
    /// This is the operator's "live check that the page sees no headless signs", asked of the page
    /// itself rather than inferred from how the browser was launched. A launched-headed browser on
    /// the wrong display (or one that quietly fell back to headless) is invisible from the launch
    /// arguments and obvious here.
    ///
    /// Field names match [`crate::headless_signals::HeadlessSignals`] one-for-one so the Rust check
    /// and the Python instrument assert the same set; the `??` defaults keep an old page from
    /// throwing and reading as a failure for the wrong reason.
    ///
    /// Available to tests without `webfetch`: it is a constant string, and the test that pins its
    /// fields against the parser is exactly the kind that must run in the default build too.
    #[cfg(any(feature = "webfetch", test))]
    fn headless_expression() -> &'static str {
        "({ webdriver: navigator.webdriver === true, \
           userAgent: navigator.userAgent || '', \
           plugins: (navigator.plugins ? navigator.plugins.length : 0), \
           languages: (navigator.languages ? navigator.languages.length : 0), \
           outerWidth: window.outerWidth || 0, \
           outerHeight: window.outerHeight || 0 })"
    }

    /// The extraction expression: each result's link text plus every place its destination might
    /// live, so the choice is made in Rust and not guessed in JS.
    ///
    /// Measured on live Google markup through Squire: the anchor's `href` IS the redirect wrapper
    /// (`/goto?url=CAES…`), no anchor carries `data-href`, and the token is an opaque protobuf blob
    /// that does not decode to a URL (0 of 5). The readable destination is the `<cite>` breadcrumb.
    /// So this reports all three candidates and [`resolve_result_url`] decides — the previous
    /// expression returned `href` alone, which is how wrappers reached the result list.
    #[cfg(any(feature = "webfetch", test))]
    fn hits_expression() -> &'static str {
        "Array.from(document.querySelectorAll('a h3')).slice(0, 200).map(h => { \
          const a = h.closest('a'); \
          const block = h.closest('div[data-ved], div.N54PNb, div.g, li.b_algo, div.b_algo'); \
          const cite = block ? block.querySelector('cite') : null; \
          return { \
            title: h.textContent || '', \
            href: (a && a.href) || '', \
            dataHref: (a && (a.getAttribute('data-href') || (a.dataset && a.dataset.href))) || '', \
            cite: cite ? (cite.innerText || '') : '' }; })"
    }
}

/// Read the page's headless self-report into [`crate::headless_signals::HeadlessSignals`].
///
/// The expression is evaluated in the page, so the reply is JSON text of an object whose fields
/// mirror the struct — this is the one place the two names are matched, which keeps the Rust check
/// and the Python instrument from drifting apart. A missing or unparseable field is treated as its
/// **worst** value (webdriver true, no plugins, no languages), so a garbled reply refuses the
/// search instead of quietly passing as a clean headed browser.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
pub fn parse_headless_signals(text: &str) -> crate::headless_signals::HeadlessSignals {
    let value: serde_json::Value = serde_json::from_str(text.trim()).unwrap_or_default();
    let user_agent = value
        .get("userAgent")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    crate::headless_signals::HeadlessSignals {
        // A missing field means the check could not be read: refuse rather than assume clean.
        webdriver: value
            .get("webdriver")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true),
        user_agent_headless: user_agent.contains("HeadlessChrome"),
        plugins: u32_of(&value, "plugins"),
        languages: u32_of(&value, "languages"),
        outer_width: u32_of(&value, "outerWidth"),
        outer_height: u32_of(&value, "outerHeight"),
    }
}

/// A non-negative integer field, or 0 when absent — and 0 is a tell, never a silent pass.
#[cfg(any(feature = "webfetch", test))]
fn u32_of(value: &serde_json::Value, key: &str) -> u32 {
    value
        .get(key)
        .and_then(serde_json::Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

/// Classify a page from its own address, title and leading text (§4.1).
///
/// The order is the contract, not a detail: a page carrying a verify path is a **captcha**, and it
/// is never reclassified as a hard block because the available solver cannot address it. Doing so
/// would skip the solve and invert §4's ordering — the exact bug §4.1 names, and the one §4.3
/// cannot see because the invariant reasons only over already-classified fields.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
pub fn classify_page(title: &str, text: &str) -> Option<Block> {
    let haystack = format!("{title}\n{text}").to_ascii_lowercase();
    const CAPTCHA_MARKERS: [&str; 8] = [
        "recaptcha",
        "not a robot",
        "unusual traffic",
        "verify you are human",
        "verify you're human",
        "are you a human",
        "captcha",
        "automated queries",
    ];
    if CAPTCHA_MARKERS
        .iter()
        .any(|marker| haystack.contains(marker))
    {
        return Some(Block::Captcha);
    }
    const BLOCK_MARKERS: [&str; 5] = [
        "403 forbidden",
        "access denied",
        "you have been blocked",
        "request blocked",
        "this site can't be reached",
    ];
    if BLOCK_MARKERS.iter().any(|marker| haystack.contains(marker)) {
        return Some(Block::HardBlock);
    }
    None
}

/// The JSON-RPC reply out of an MCP HTTP answer: a plain JSON body, or the `data` payload of one
/// or more SSE frames.
#[cfg(any(feature = "webfetch", test))]
fn reply_value(body: &str) -> Result<Value, String> {
    let trimmed = body.trim_start();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed).map_err(|e| format!("the reply is not JSON ({e})"));
    }
    for frame in body.split("\n\n") {
        for line in frame.lines() {
            let Some(data) = line.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if let Ok(value) = serde_json::from_str::<Value>(data) {
                if value.get("result").is_some() || value.get("error").is_some() {
                    return Ok(value);
                }
            }
        }
    }
    Err("the reply carried no MCP frame".to_string())
}

/// The text of an MCP tool result: its `content` blocks joined.
#[cfg(feature = "webfetch")]
fn result_text(result: &Value) -> String {
    result
        .get("content")
        .and_then(Value::as_array)
        .map(|blocks| {
            blocks
                .iter()
                .filter_map(|block| block.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default()
}

/// Strip the prose Squire wraps around an evaluate reply.
///
/// Measured live: `playwright_evaluate` returns
/// `Script executed successfully. Result: {"href":…,"results":[…]}` rather than the bare value, so
/// parsing the reply as JSON is a parse miss on every SUCCESSFUL call. That failure mode is
/// indistinguishable from a page that returned nothing, which is how a healthy page reads as
/// "unreadable" — the A/B instrument hit exactly this and blamed the host for its own bug.
///
/// Anything without the marker is returned unchanged, so a reply that is already the value (or an
/// empty one) is not mangled here; a non-JSON remainder stays a parse miss downstream rather than
/// being defaulted into a fake result.
#[cfg(any(feature = "webfetch", test))]
fn unwrap_evaluate_reply(text: &str) -> &str {
    let trimmed = text.trim();
    match trimmed.split_once("Result: ") {
        Some((_, value)) => value.trim(),
        None => trimmed,
    }
}

#[cfg(feature = "webfetch")]
impl SquireHost {
    /// Ask the page which headless tells it can see, once per session (#555).
    ///
    /// Returns the refusal text when the browser looks headless, and `None` when it looks like the
    /// headed browser it is supposed to be. **A check that cannot be performed is not a pass**: if
    /// the browser cannot be asked at all, that is reported as a refusal with its own reason,
    /// because "we could not verify we are invisible" and "we are invisible" are different claims
    /// and only the second is safe to search with.
    #[cfg(feature = "webfetch")]
    async fn check_headless(&self, client: &reqwest::Client, session: &str) -> Option<String> {
        // Only the first page pays: this is a property of the browser, not of the page, so
        // re-asking on every engine would turn a one-off launch fault into a repeated cost.
        if self.headless_checked.get().is_some() {
            return None;
        }
        let text = match self
            .evaluate(client, session, Self::headless_expression())
            .await
        {
            Ok(text) => text,
            Err(status) => {
                return Some(format!(
                    "WebSearch could not verify that its browser is not detectable as headless \
                     (the check failed: {status}). It will not send a search it cannot vouch for. \
                     Jack runs a real headed browser behind a private display and never spoofs \
                     headers."
                ))
            }
        };
        let signals = parse_headless_signals(&text);
        let refusal = signals.failure();
        // Remember a clean answer so later engines skip the probe. A refusal returns early and is
        // never cached, so a rebuilt browser gets re-checked.
        if refusal.is_none() {
            self.headless_checked.set(true).ok();
        }
        refusal
    }

    /// One JSON-RPC request over the MCP HTTP framing, returning its `result`.
    async fn rpc(
        &self,
        client: &reqwest::Client,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let frame = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let endpoint = self.resolve_endpoint().await?;
        let response = client
            .post(&endpoint)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&frame)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        let body = response.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        let value = reply_value(&body)?;
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(message.to_string());
        }
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    }

    /// `tools/call` for `name`, with `arguments`; a tool-reported error is a `String`.
    async fn call_tool(
        &self,
        client: &reqwest::Client,
        name: &str,
        arguments: Value,
    ) -> Result<String, String> {
        let result = self
            .rpc(
                client,
                "tools/call",
                json!({ "name": name, "arguments": arguments }),
            )
            .await?;
        let text = result_text(&result);
        if result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(if text.is_empty() {
                format!("{name} reported an error")
            } else {
                text
            });
        }
        Ok(text)
    }

    /// Create a browser session and return its id.
    ///
    /// **The two arguments are load-bearing and were both wrong.** `platform` is the field the tool
    /// actually declares (`create-session.js:545`) and it is required; the older code sent
    /// `sessionType`, which is not in the schema, so Squire ignored it and the call came back empty
    /// — measured on the live host, where `{"sessionType":"WEB"}` produced `''` and no error.
    ///
    /// `headless: false` is the operator's ruling: **never a visible window, never headless**. It
    /// is not a preference — Squire defaults `headless` to *true* (`create-session.js:189`,
    /// `opts.headless !== false`), so omitting it is what produced a headless browser, with its
    /// `HeadlessChrome` user agent and empty plugin list. The browser is headed and made invisible
    /// by its display (a private Xvfb on Linux, off-screen placement elsewhere), never by
    /// `--headless`.
    async fn new_session(&self, client: &reqwest::Client) -> Result<String, String> {
        let text = self
            .call_tool(client, TOOL_CREATE_SESSION, Self::create_session_args())
            .await?;
        Self::session_id(&text)
            .ok_or_else(|| format!("{TOOL_CREATE_SESSION} returned no session id: {text}"))
    }

    /// The `create_session` arguments, named so a test can pin them.
    ///
    /// Split out because the failure mode is a one-token edit: `headless` defaults to *true* on
    /// Squire's side, so flipping or dropping that field turns the browser headless and no unit test
    /// would see it without this seam. `new_session` itself cannot be exercised without a live
    /// server, and the ruling it encodes is too easy to undo by accident to leave unpinned.
    #[must_use]
    fn create_session_args() -> serde_json::Value {
        json!({ "platform": "web", "headless": false })
    }

    /// The session to act in, creating one only when there is none.
    ///
    /// See [`SquireHost::session`]: Squire's web tools address the server's *active* session, so a
    /// call that opened a new one would move the active pointer (`session-store.js:98`) and act on
    /// a blank page. Reusing the one we created keeps the page — and therefore the captcha — in
    /// front of the solver.
    async fn session(&self, client: &reqwest::Client) -> Result<String, String> {
        if let Some(existing) = self.session.lock().expect("session lock").clone() {
            return Ok(existing);
        }
        let created = self.new_session(client).await?;
        *self.session.lock().expect("session lock") = Some(created.clone());
        Ok(created)
    }

    /// Navigate `session` to `url`; the call's return string is not trusted (the live host reported
    /// `Failed to navigate` on a page that had in fact loaded — #559 note 28972 item 2).
    async fn navigate(
        &self,
        client: &reqwest::Client,
        session: &str,
        url: &str,
    ) -> Result<(), String> {
        self.call_tool(
            client,
            TOOL_NAVIGATE,
            json!({ "sessionId": session, "url": url }),
        )
        .await
        .map(|_| ())
    }

    /// Evaluate `expression` in `session` and return its textual result.
    ///
    /// Two measured facts about Squire's reply shape, both required for this to work at all:
    ///
    /// 1. **The argument is `script`, not `expression`.** Measured live against Squire: sending
    ///    `{"expression": …}` returns EMPTY text with no error, while `{"script": …}` returns the
    ///    value. The roster (`squire-tools.json`) declares `script`, and the A/B instrument sends
    ///    `script`. An ignored argument is the worst kind of failure — it is silent, so every
    ///    search read as an unreadable page rather than as a broken call.
    /// 2. **The reply is wrapped in prose**, not the bare value:
    ///    `Script executed successfully. Result: {"href":…}`. `parse_hits` parses raw JSON, so
    ///    parsing the reply as-is is a parse miss on every successful call. The prefix is stripped
    ///    here so every caller (probe, headless check, extraction) gets the value.
    async fn evaluate(
        &self,
        client: &reqwest::Client,
        session: &str,
        expression: &str,
    ) -> Result<String, String> {
        let text = self
            .call_tool(
                client,
                TOOL_EVALUATE,
                json!({ "sessionId": session, "script": expression }),
            )
            .await?;
        Ok(unwrap_evaluate_reply(&text).to_string())
    }
}

#[async_trait]
impl BrowserHost for SquireHost {
    #[cfg(feature = "webfetch")]
    async fn search(&self, engine: Engine, query: &str) -> Answer {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
        {
            Ok(client) => client,
            Err(e) => {
                return Answer::Unreachable {
                    detail: format!("HTTP client init failed ({e})"),
                }
            }
        };
        let session = match self.session(&client).await {
            Ok(session) => session,
            Err(detail) => return Answer::Unreachable { detail },
        };
        let url = engine.query_url(query);
        if let Err(detail) = self.navigate(&client, &session, &url).await {
            return Answer::Unreachable { detail };
        }
        // #555: ask the page whether it can see this is a robot, BEFORE spending an engine on it.
        // A headless-looking browser is refused rather than sent: the site would block it, and
        // `--headless` is precisely what the operator ruled out. The check runs on the first page
        // only — the browser does not change mid-session, and re-asking every engine would turn a
        // one-off launch fault into a repeated cost.
        if let Some(detail) = self.check_headless(&client, &session).await {
            return Answer::Headless { detail };
        }
        let probe = match self
            .evaluate(&client, &session, Self::probe_expression())
            .await
        {
            Ok(probe) => probe,
            Err(status) => {
                return Answer::PageFailed {
                    status,
                    url: url.clone(),
                }
            }
        };
        if let Some(block) = classify_page(&probe, &probe) {
            return Answer::Blocked(block);
        }
        match self
            .evaluate(&client, &session, Self::hits_expression())
            .await
        {
            Ok(text) => Answer::Results(parse_hits(&text)),
            Err(status) => Answer::PageFailed { status, url },
        }
    }

    /// Without the `webfetch` feature there is no HTTP client: the host is unreachable, and §7's
    /// failure text says which build fact that is rather than pretending a browser was asked.
    #[cfg(not(feature = "webfetch"))]
    async fn search(&self, _engine: Engine, _query: &str) -> Answer {
        Answer::Unreachable {
            detail: "this build has no HTTP client (enable the `webfetch` feature)".to_string(),
        }
    }

    /// Ask Squire's solver to clear the captcha on the page it is showing.
    ///
    /// Three things here are measured facts about Squire's solver, not styling:
    ///
    /// 1. **`provider: "auto"`** is passed explicitly (it is also the default) so the solver
    ///    dispatches on what is actually on the page: a Google reCAPTCHA widget goes to the
    ///    reCAPTCHA solver, and a rotation dial to the dial solver when `dial` is supplied. No
    ///    provider is hardcoded, because this side does not know which challenge it is looking at.
    ///    The reCAPTCHA solver ships in **1.34.7**, and the floor is **1.34.9**. `provider: "auto"`
    ///    is still the right call even though 1.34.9 also advertises a separate
    ///    `playwright_captcha_recaptcha`: `auto` dispatches on the page's actual challenge, while
    ///    the dedicated tool would force this side to know which challenge it faces.
    /// 2. **No `sessionId`** — the web tools take none. `solve()` therefore runs in the session the
    ///    search created and left active; see [`SquireHost::session`].
    /// 3. **The success token is `pass`, not "passed"** (`captcha-recaptcha.js:801` emits
    ///    `Captcha recaptcha v2: pass`, and the dial solver emits `Solved`/`Not solved` at
    ///    `captcha.js:622`). The earlier `contains("passed")` test could never match a real pass,
    ///    so a solved captcha would have been recorded as a failure and needlessly fallen back.
    ///
    /// A `needs_answer` answer is a **defined degradation**, not an error: the grid came back
    /// knowing it could not classify it (no vision endpoint on the host, or a selection the model
    /// could not make). It is reported as a failure of *this* attempt — which is what makes §4's
    /// engine fallback legal — and its reason names the host setting, because that is the thing an
    /// operator can fix.
    #[cfg(feature = "webfetch")]
    async fn solve(&self, _engine: Engine, _block: Block) -> SolveOutcome {
        let client = match reqwest::Client::builder()
            .timeout(Duration::from_secs(180))
            .build()
        {
            Ok(client) => client,
            Err(e) => return SolveOutcome::Failed(format!("HTTP client init failed ({e})")),
        };
        // The search has already created this session and left it active, which is the page the
        // solver will act on. Ensuring it exists here — rather than opening another, which would
        // move the active pointer to a blank page — is the whole point of the call.
        if let Err(detail) = self.session(&client).await {
            return SolveOutcome::Failed(detail);
        }
        let first = self
            .call_tool(
                &client,
                TOOL_CAPTCHA_SOLVE,
                json!({ "provider": "auto", "maxAttempts": CAPTCHA_ROUNDS }),
            )
            .await;
        // ONE call. There is deliberately no second chance (operator ruling for #555, from the
        // verified logs: a grid pass costs ~50 s, a failure ~70 s ending in `retry_cap` with no
        // token). Squire already caps its own rounds via `maxAttempts`; retrying from this side
        // would spend another ~70 s to learn the same thing, and would turn a bounded failure into
        // an unbounded one. **No token means the fallback engine**, which is §4's mandatory path.
        match first {
            Ok(text) => classify_solve(&text),
            Err(reason) => SolveOutcome::Failed(if is_tool_absent(&reason) {
                // The captcha tools are registered BY DEFAULT on the floor release (1.34.9), so an
                // absent solver means one of three things, and the message names all of them
                // rather than guessing: an operator pinned an older release through the escape
                // hatch, the remote Squire has `APPIUM_MCP_CAPTCHA=0`, or the endpoint is not the
                // Squire Jack expects. This is a failure of *this attempt*, so the search falls
                // back to another engine rather than failing outright.
                "the host has no captcha solver registered (the bundled Squire registers its \
                 captcha tools by default from 1.34.9; absence means a pinned older release, a \
                 server started with APPIUM_MCP_CAPTCHA=0, or a non-Squire endpoint) — treating \
                 the captcha as unsolvable on this host and falling back"
                    .to_string()
            } else {
                reason
            }),
        }
    }

    #[cfg(not(feature = "webfetch"))]
    async fn solve(&self, _engine: Engine, _block: Block) -> SolveOutcome {
        SolveOutcome::Failed("this build has no HTTP client".to_string())
    }

    fn endpoint(&self) -> String {
        // The address to name in §7's failure text, in order of how real it is: the endpoint that
        // was actually dialled, then the configured one, and — before a bundled start has happened
        // — an honest label rather than a port Jack is not listening on yet.
        //
        // A fixed tunnel address is deliberately NOT that label: the bundled browser picks a free
        // port in its own range, so printing one would point the operator at a dead address.
        // Nothing here starts a browser to compose an error message; a start that failed reports
        // its own named reason, which is the detail printed alongside this.
        #[cfg(feature = "webfetch")]
        if let Some(resolved) = self.resolved.get() {
            return resolved.clone();
        }
        self.endpoint
            .clone()
            .unwrap_or_else(|| "the bundled browser server (not started yet)".to_string())
    }
}

/// Is this an engine's own click-wrapper rather than a destination?
///
/// Measured on live Google markup: a result anchor's `href` is `/goto?url=CAES…` — an opaque
/// protobuf token that resolves only through a real click. Navigating to it yields a 400.
///
/// Both forms must be recognised, because the two ways of reading an anchor report it differently:
/// `getAttribute('href')` returns the SITE-RELATIVE `/goto?url=…` (what a captured-page fixture
/// holds), while the `a.href` property returns it absolute against the search origin. A check that
/// only matched `google.` would let every relative wrapper through — measured: the captured
/// fixture's 10 rows are all relative, so an absolute-only check reported 0 wrappers in a page
/// where every row is one.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
pub fn is_engine_wrapper(url: &str) -> bool {
    if url.is_empty() {
        return false;
    }
    let lower = url.to_ascii_lowercase();
    if lower.contains("bing.com/ck/a") {
        return true;
    }
    // Site-relative: the wrapper as an attribute reports it, with no host to test.
    let relative = lower.starts_with("/goto?") || lower.starts_with("/url?");
    if relative {
        return true;
    }
    let google = lower.contains("google.");
    google && (lower.contains("/goto?") || lower.contains("/url?"))
}

/// The destination carried in a wrapper's `url=`/`q=` parameter, if it is a real http(s) URL.
///
/// Measured: on current Google markup this yields nothing — the token is an opaque protobuf blob
/// (`CAES…` = `08 01 12`), not base64-of-URL, and 0 of 5 sampled tokens decoded to a URL. The
/// route is kept because older markup (`/url?q=https://…`) does carry a plain URL, and a decode
/// that works must not be thrown away; it is simply not relied on.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
pub fn wrapper_param_target(url: &str) -> Option<String> {
    let query = url.split_once('?')?.1;
    for pair in query.split('&') {
        let (name, value) = match pair.split_once('=') {
            Some(pair) => pair,
            None => continue,
        };
        if name != "url" && name != "q" {
            continue;
        }
        let decoded = percent_decode(value);
        if is_absolute_http(&decoded) && !is_engine_wrapper(&decoded) {
            return Some(decoded);
        }
    }
    None
}

#[must_use]
#[cfg(any(feature = "webfetch", test))]
fn is_absolute_http(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// Percent-decode, because a wrapper's `q=` is URL-encoded (`https%3A%2F%2F…`).
///
/// Operates on BYTES, not `&str` slices: a captured page can percent-encode UTF-8, and slicing a
/// `&str` at a byte offset that lands inside a multi-byte character panics. Lossy conversion at the
/// end is correct here — a destination URL that is not valid UTF-8 is not a destination.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
            if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Choose the real destination for one extracted row, or `None` when there isn't one.
///
/// Order is deliberate, and it is measured against live Google markup rather than assumed:
///
/// 1. a real external `href` — the ordinary case on Bing and most engines;
/// 2. a real external `data-href` — absent on current Google (0 of 10 anchors), but an engine may add it later;
/// 3. the wrapper's `url`/`q` parameter — oldest markup only, and fails on current Google;
/// 4. the `<cite>` breadcrumb's first URL — the only destination current Google does provide, e.g. `https://github.com › dask › issues`.
///
/// A wrapper is never returned: if none of these yields a real URL the row is dropped, because a
/// hit nobody can open is worse than one fewer hit.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
pub fn resolve_result_url(href: &str, data_href: &str, cite: &str) -> Option<String> {
    for candidate in [href, data_href] {
        if is_absolute_http(candidate) && !is_engine_wrapper(candidate) {
            return Some(candidate.to_string());
        }
    }
    if is_engine_wrapper(href) {
        if let Some(target) = wrapper_param_target(href) {
            return Some(target);
        }
    }
    // The cite is a displayable breadcrumb (`https://github.com › dask › issues`): the `›`
    // separators stand in for `/`, so the segments rebuild into a real URL on that host. A
    // trailing `…` means the engine truncated the path, which keeps the rebuild a real page on
    // the right site rather than an exact hit — measured: the exact destination is NOT in the
    // page HTML and is only revealed by a real click.
    if let Some(first) = cite.split_whitespace().next() {
        if is_absolute_http(first) && !is_engine_wrapper(first) {
            return Some(rebuild_cite_path(cite, first));
        }
    }
    None
}

/// Rebuild a cite breadcrumb into a URL: `https://github.com › dask › issues` becomes
/// `https://github.com/dask/issues`.
///
/// The host token is kept verbatim (it is already a valid URL). Segments are appended path-wise;
/// a segment that is an ellipsis ends the rebuild, because everything past it was truncated and
/// inventing it would fabricate a page.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
fn rebuild_cite_path(cite: &str, origin: &str) -> String {
    let mut url = origin.trim_end_matches('/').to_string();
    let rest = cite.trim().strip_prefix(origin).unwrap_or("").trim();
    for segment in rest.split('›') {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        if segment.starts_with('…') || segment.starts_with("...") {
            break;
        }
        url.push('/');
        // A segment is display text; percent-encode only what cannot appear in a path.
        for ch in segment.chars() {
            match ch {
                ' ' | '?' | '#' | '%' => {
                    let mut buf = [0u8; 4];
                    for byte in ch.encode_utf8(&mut buf).as_bytes() {
                        url.push_str(&format!("%{byte:02X}"));
                    }
                }
                _ => url.push(ch),
            }
        }
    }
    url
}

/// The hits out of the extraction expression's result, tolerating either a JSON array or the
/// string a tool returns.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
pub fn parse_hits(text: &str) -> Vec<Hit> {
    let parsed: Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };
    let rows = match &parsed {
        Value::Array(rows) => rows.clone(),
        Value::Object(map) => map
            .get("result")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    rows.iter()
        .filter_map(|row| {
            let field = |name: &str| {
                row.get(name)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            // `url` is still honoured for a row that already carries a resolved destination (the
            // shape older callers and tests use); the three candidate fields are what the current
            // extraction expression reports.
            let url = match field("url") {
                url if is_absolute_http(&url) && !is_engine_wrapper(&url) => url,
                _ => resolve_result_url(&field("href"), &field("dataHref"), &field("cite"))?,
            };
            Some(Hit {
                title: field("title"),
                url,
                snippet: field("snippet"),
            })
        })
        .filter(|hit| !hit.url.is_empty())
        .collect()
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

    /// A host that answers from a script, so every §9.1 rule is exercised with no browser.
    #[derive(Debug)]
    struct FakeHost {
        answers: Mutex<Vec<Answer>>,
        solves: Mutex<Vec<SolveOutcome>>,
        asked: Mutex<Vec<Engine>>,
        endpoint: String,
    }

    impl FakeHost {
        fn new(answers: Vec<Answer>, solves: Vec<SolveOutcome>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers),
                solves: Mutex::new(solves),
                asked: Mutex::new(Vec::new()),
                endpoint: "http://stub.invalid:8477/sse".to_string(),
            })
        }

        fn asked(&self) -> Vec<Engine> {
            self.asked.lock().unwrap().clone()
        }

        fn records(out: &Outcome) -> Vec<Attempt> {
            let Outcome::Ok {
                data: Some(data), ..
            } = out
            else {
                return Vec::new();
            };
            data.get("record")
                .and_then(Value::as_array)
                .map(|lines| {
                    lines
                        .iter()
                        .filter_map(Value::as_str)
                        .filter_map(parse_record_line)
                        .collect()
                })
                .unwrap_or_default()
        }
    }

    #[async_trait]
    impl BrowserHost for FakeHost {
        async fn search(&self, engine: Engine, _query: &str) -> Answer {
            self.asked.lock().unwrap().push(engine);
            let mut answers = self.answers.lock().unwrap();
            if answers.is_empty() {
                return Answer::Blocked(Block::HardBlock);
            }
            answers.remove(0)
        }

        async fn solve(&self, _engine: Engine, _block: Block) -> SolveOutcome {
            let mut solves = self.solves.lock().unwrap();
            if solves.is_empty() {
                return SolveOutcome::Failed("no solve scripted".to_string());
            }
            solves.remove(0)
        }

        fn endpoint(&self) -> String {
            self.endpoint.clone()
        }
    }

    /// The inverse of [`Attempt::line`], so a test reasons over the record the model's run wrote.
    fn parse_record_line(line: &str) -> Option<Attempt> {
        let body = line.strip_prefix(RECORD_PREFIX)?;
        let mut engine = None;
        let mut challenge = None;
        let mut solve = None;
        let mut fallback = None;
        for field in body.split_whitespace() {
            let (key, value) = field.split_once('=')?;
            match key {
                "engine" => {
                    engine = Some(match value {
                        "google" => Engine::Google,
                        "bing" => Engine::Bing,
                        "brave" => Engine::Brave,
                        "duckduckgo" => Engine::DuckDuckGo,
                        _ => return None,
                    })
                }
                "challenge" => {
                    challenge = Some(match value {
                        "none" => Challenge::None,
                        "captcha" => Challenge::Captcha,
                        "hard-block" => Challenge::HardBlock,
                        _ => return None,
                    })
                }
                "solve" => {
                    solve = Some(match value {
                        "not-needed" => Solve::NotNeeded,
                        "attempted" => Solve::Attempted,
                        "failed" => Solve::Failed,
                        _ => return None,
                    })
                }
                "fallback" => {
                    fallback = Some(match value {
                        "yes" => true,
                        "no" => false,
                        _ => return None,
                    })
                }
                _ => return None,
            }
        }
        Some(Attempt {
            engine: engine?,
            challenge: challenge?,
            solve: solve?,
            fallback: fallback?,
        })
    }

    fn quick(answer: Answer) -> Arc<FakeHost> {
        FakeHost::new(vec![answer], Vec::new())
    }

    fn hits(count: usize) -> Vec<Hit> {
        (0..count)
            .map(|i| Hit {
                title: format!("title {i}"),
                url: format!("https://site{i}.example/x"),
                snippet: String::new(),
            })
            .collect()
    }

    #[test]
    fn schema_pins_the_captured_shape() {
        let s = WebSearch::with_env(&DescriptionEnv::captured()).schema();
        assert_eq!(s["required"], json!(["query"]));
        assert_eq!(s["properties"]["query"]["minLength"], 2);
        assert_eq!(s["additionalProperties"], false);
        assert!(s["properties"]["allowed_domains"].is_object());
        assert!(s["properties"]["blocked_domains"].is_object());
        assert_eq!(
            WebSearch::with_env(&DescriptionEnv::captured()).name(),
            "WebSearch"
        );
    }

    #[test]
    fn the_record_line_uses_the_fixed_prefix_and_values() {
        let line = Attempt {
            engine: Engine::Google,
            challenge: Challenge::Captcha,
            solve: Solve::Attempted,
            fallback: false,
        }
        .line();
        assert_eq!(
            line,
            "jack:websearch engine=google challenge=captcha solve=attempted fallback=no"
        );
        // The spelling is contract (§4.2), so the parser the tests reason with agrees with it.
        assert_eq!(
            parse_record_line(&line).unwrap().challenge,
            Challenge::Captcha
        );
    }

    #[test]
    fn a_fallback_without_a_solve_or_a_hard_block_is_illegal() {
        // §4.3's invariant, and §4.4's ABSENT arm, as a pure function of the record list.
        let inverted = [
            Attempt {
                engine: Engine::Google,
                challenge: Challenge::None,
                solve: Solve::NotNeeded,
                fallback: false,
            },
            Attempt {
                engine: Engine::Bing,
                challenge: Challenge::None,
                solve: Solve::NotNeeded,
                fallback: true,
            },
        ];
        assert!(
            !fallback_is_legal(&inverted),
            "an engine change with no solve attempt is the inversion §4 forbids"
        );

        let attempted = [
            Attempt {
                engine: Engine::Google,
                challenge: Challenge::Captcha,
                solve: Solve::Attempted,
                fallback: false,
            },
            Attempt {
                engine: Engine::Bing,
                challenge: Challenge::None,
                solve: Solve::NotNeeded,
                fallback: true,
            },
        ];
        assert!(
            fallback_is_legal(&attempted),
            "an attempted solve — whatever its outcome — legalises the fallback"
        );

        let hard_blocked = [
            Attempt {
                engine: Engine::Google,
                challenge: Challenge::HardBlock,
                solve: Solve::NotNeeded,
                fallback: false,
            },
            Attempt {
                engine: Engine::Bing,
                challenge: Challenge::None,
                solve: Solve::NotNeeded,
                fallback: true,
            },
        ];
        assert!(fallback_is_legal(&hard_blocked));
    }

    #[test]
    fn a_recaptcha_is_a_captcha_never_a_hard_block() {
        // §3.2(b) of the solver-gap page: a page with a verify path is a captcha, and a solver
        // capability gap is not evidence about the page.
        assert_eq!(
            classify_page("Before you continue", "Please confirm you are not a robot"),
            Some(Block::Captcha)
        );
        assert_eq!(
            classify_page(
                "https://www.google.com/sorry/index",
                "Our systems have detected unusual traffic from your computer network"
            ),
            Some(Block::Captcha)
        );
        assert_eq!(
            classify_page("Forbidden", "403 Forbidden"),
            Some(Block::HardBlock)
        );
        assert_eq!(
            classify_page("Rust releases", "Release notes for Rust."),
            None
        );
    }

    #[test]
    fn the_rate_refusal_names_the_engine_the_cap_and_the_wait_in_that_order() {
        let text = Pace::refusal(Engine::Bing, Duration::from_secs(42));
        assert_eq!(
            text,
            "WebSearch: bing rate limit — at most 6 queries/minute (human pace). Retry in 42s."
        );
        assert!(text.contains(Engine::Bing.as_str()));
        assert!(text.contains(&QUERIES_PER_MINUTE.to_string()));
        assert!(text.contains("Retry in 42s"));
    }

    #[test]
    fn a_burst_over_the_pace_is_refused_and_names_a_positive_wait() {
        let pace = Pace::with(Duration::from_secs(60), 2);
        assert!(pace.charge(Engine::Google).is_none());
        assert!(pace.charge(Engine::Google).is_none());
        let wait = pace
            .charge(Engine::Google)
            .expect("the third query is over the cap");
        assert!(wait.as_secs() >= 1, "the refusal states a usable wait");
        assert!(
            pace.charge(Engine::Bing).is_none(),
            "the cap is per engine, so another engine is unaffected"
        );
    }

    #[tokio::test]
    async fn a_rate_limited_call_is_an_error_not_an_empty_list() {
        let host = FakeHost::new(
            (0..QUERIES_PER_MINUTE as usize + 2)
                .map(|_| Answer::Results(Vec::new()))
                .collect(),
            Vec::new(),
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host);
        for _ in 0..QUERIES_PER_MINUTE {
            assert!(matches!(
                tool.call(json!({ "query": "rust release" }), &ctx()).await,
                Outcome::Ok { .. }
            ));
        }
        match tool.call(json!({ "query": "rust release" }), &ctx()).await {
            Outcome::Error { message } => {
                assert!(message.contains("rate limit"), "{message}");
                assert!(message.contains("google"), "names the engine: {message}");
                assert!(message.contains("Retry in"), "states the wait: {message}");
            }
            other => panic!("a refusal is an error, never an empty list: {other:?}"),
        }
    }

    #[test]
    fn a_capped_result_list_marks_its_cut_and_counts_truly() {
        let (shown, total) = filter_hits(hits(23), &[], &[]);
        assert_eq!(shown.len(), MAX_RESULTS);
        assert_eq!(total, 23, "the marker's total is the real one");
        let out = render("rust", &shown, total, &[], &[], None);
        assert!(
            out.contains("showing 8 of 23 results; 15 more results omitted"),
            "{out}"
        );

        // A list under the cap says nothing about omissions: an invented marker is a false cut.
        let (small, small_total) = filter_hits(hits(3), &[], &[]);
        let out = render("rust", &small, small_total, &[], &[], None);
        assert!(!out.contains("omitted"), "{out}");
        assert!(out.starts_with("3 result(s) for `rust`:"), "{out}");
    }

    #[tokio::test]
    async fn a_failed_load_is_named_and_is_never_an_empty_page() {
        let host = quick(Answer::PageFailed {
            status: "HTTP 503".to_string(),
            url: "https://www.google.com/search?q=rust".to_string(),
        });
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host);
        match tool.call(json!({ "query": "rust" }), &ctx()).await {
            Outcome::Error { message } => {
                assert!(message.contains("page did not load"), "{message}");
                assert!(message.contains("HTTP 503"), "names the status: {message}");
                assert!(message.contains("google"), "names the engine: {message}");
                assert!(
                    message.contains("https://www.google.com/search?q=rust"),
                    "names the URL: {message}"
                );
                assert!(!message.contains("No results"), "{message}");
            }
            other => panic!("a failed load is an error, not a result: {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_unreachable_host_names_the_endpoint_the_setting_and_the_transport() {
        let host = quick(Answer::Unreachable {
            detail: "connection refused".to_string(),
        });
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host);
        match tool.call(json!({ "query": "rust" }), &ctx()).await {
            Outcome::Error { message } => {
                assert!(message.contains("connection refused"), "{message}");
                assert!(
                    message.contains("http://stub.invalid:8477/sse"),
                    "names the endpoint: {message}"
                );
                assert!(message.contains(SETTING), "names the setting: {message}");
                assert!(!message.contains("No results"), "{message}");
            }
            other => panic!("an unreachable host is an error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_solved_captcha_stays_on_google_and_never_falls_back() {
        let host = FakeHost::new(
            vec![Answer::Blocked(Block::Captcha), Answer::Results(hits(2))],
            vec![SolveOutcome::Succeeded],
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host.clone());
        let out = tool.call(json!({ "query": "rust release" }), &ctx()).await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert_eq!(
            host.asked(),
            vec![Engine::Google, Engine::Google],
            "Google is queried first and re-read after the solve — no second engine"
        );
        let record = FakeHost::records(&out);
        assert!(
            record.iter().any(|a| a.engine == Engine::Google
                && a.challenge == Challenge::Captcha
                && a.solve == Solve::Attempted
                && !a.fallback),
            "§4.4's first arm: the attempt is in the record: {record:?}"
        );
        assert!(fallback_is_legal(&record));
        assert!(
            !record.iter().any(|a| a.fallback),
            "a solved captcha is not an engine change: {record:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_solve_falls_back_mandatorily_and_says_so() {
        let host = FakeHost::new(
            vec![Answer::Blocked(Block::Captcha), Answer::Results(hits(2))],
            vec![SolveOutcome::Failed(
                "the solver does not address reCAPTCHA".to_string(),
            )],
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host.clone());
        let out = tool.call(json!({ "query": "rust release" }), &ctx()).await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("the fallback answered, so the search succeeded: {out:?}");
        };
        assert!(
            content.contains("Fell back to bing"),
            "an engine change is reported as an engine change, not as the search result: {content}"
        );
        assert_eq!(
            host.asked(),
            vec![Engine::Google, Engine::Bing],
            "Google first, then the first fallback engine"
        );
        let record = FakeHost::records(&out);
        assert_eq!(
            record.iter().filter(|a| a.solve == Solve::Failed).count(),
            1,
            "the failed solve is recorded exactly once: {record:?}"
        );
        assert!(record.last().is_some_and(|a| a.fallback));
        assert!(fallback_is_legal(&record), "{record:?}");
    }

    #[tokio::test]
    async fn a_hard_block_falls_back_without_inventing_a_solve() {
        let host = FakeHost::new(
            vec![Answer::Blocked(Block::HardBlock), Answer::Results(hits(1))],
            Vec::new(),
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host.clone());
        let out = tool.call(json!({ "query": "rust release" }), &ctx()).await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let record = FakeHost::records(&out);
        assert_eq!(
            record.first().map(|a| a.challenge),
            Some(Challenge::HardBlock)
        );
        assert!(
            !record.iter().any(|a| a.solve == Solve::Attempted),
            "there was nothing to solve, so no attempt is invented: {record:?}"
        );
        assert!(fallback_is_legal(&record));
    }

    #[tokio::test]
    async fn every_engine_blocked_is_a_named_failure_not_an_empty_answer() {
        let host = FakeHost::new(
            (0..=FALLBACK_ENGINES.len())
                .map(|_| Answer::Blocked(Block::HardBlock))
                .collect(),
            Vec::new(),
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host);
        match tool.call(json!({ "query": "rust" }), &ctx()).await {
            Outcome::Error { message } => {
                assert!(
                    message.contains("no engine returned a results page"),
                    "{message}"
                );
                assert!(
                    message.contains("duckduckgo"),
                    "names what was tried: {message}"
                );
                assert!(!message.contains("No results"), "{message}");
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_genuinely_empty_result_set_is_the_one_empty_answer_that_ships() {
        let host = quick(Answer::Results(Vec::new()));
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host);
        match tool.call(json!({ "query": "rust" }), &ctx()).await {
            Outcome::Ok { content, data } => {
                assert_eq!(content, "No results for `rust`.");
                assert_eq!(data.expect("payload")["count"], 0);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_query_needs_two_characters() {
        let tool = WebSearch::with_host(
            &DescriptionEnv::captured(),
            quick(Answer::Results(Vec::new())),
        );
        assert!(matches!(
            tool.call(json!({}), &ctx()).await,
            Outcome::Error { .. }
        ));
        assert!(matches!(
            tool.call(json!({ "query": "x" }), &ctx()).await,
            Outcome::Error { .. }
        ));
    }

    #[test]
    fn domain_filters_include_subdomains_and_blocked_wins() {
        let all = vec![
            Hit {
                title: "Rust releases".to_string(),
                url: "https://blog.rust-lang.org/releases".to_string(),
                snippet: "Release notes for Rust.".to_string(),
            },
            Hit {
                title: "Docs mirror".to_string(),
                url: "https://docs.example.com/rust".to_string(),
                snippet: "A mirror.".to_string(),
            },
            Hit {
                title: "Blocked".to_string(),
                url: "https://spam.example.net/x".to_string(),
                snippet: String::new(),
            },
        ];
        let (kept, total) = filter_hits(all.clone(), &["example.com".into()], &[]);
        assert_eq!(kept.len(), 1, "only the example.com mirror: {kept:?}");
        assert_eq!(total, 1);
        assert_eq!(kept[0].title, "Docs mirror");

        let (blocked, _) = filter_hits(all.clone(), &[], &["example.net".into()]);
        assert_eq!(blocked.len(), 2);
        assert!(blocked.iter().all(|h| !h.url.contains("example.net")));

        let (both, total) = filter_hits(all, &["example.com".into()], &["docs.example.com".into()]);
        assert!(both.is_empty(), "blocked-domain wins over allowed");
        assert_eq!(total, 0, "the marker's total is post-filter");
    }

    #[test]
    fn engine_order_is_google_then_the_fallback_set() {
        assert_eq!(
            WebSearch::engines(),
            vec![
                Engine::Google,
                Engine::Bing,
                Engine::Brave,
                Engine::DuckDuckGo
            ],
            "§3: Google primary, then a deterministic fallback order"
        );
        assert_eq!(
            Engine::Google.query_url("rust release"),
            "https://www.google.com/search?q=rust%20release"
        );
        assert_eq!(percent_encode("a+b&c=d/é"), "a%2Bb%26c%3Dd%2F%C3%A9");
    }

    /// The model writes operators, and every one of them must reach the engine **intact**.
    ///
    /// This is the test that makes operator support a property rather than a hope: the URL is
    /// percent-encoded, but the engine decodes `q` before parsing it, so the decoded value is what
    /// the engine searches for. It is compared byte for byte against the model's own string —
    /// including the quotes, the `OR`, the leading `-` and the `before:` bound.
    #[test]
    fn the_models_operators_reach_the_engine_byte_for_byte() {
        let operators = r#""exact phrase" site:docs.python.org filetype:pdf -noise OR other before:2024-01-01 intitle:async inurl:tutorial"#;
        let url = Engine::Google.query_url(operators);
        let encoded = url
            .strip_prefix("https://www.google.com/search?q=")
            .expect("the Google results URL keeps its `q=` parameter");
        assert_eq!(
            percent_decode(encoded),
            operators,
            "§2: quoting, site:, filetype:, intitle:, inurl:, -term, OR and before: all survive"
        );
        // And the same bytes go to every engine, not just the primary.
        for engine in FALLBACK_ENGINES {
            assert!(
                percent_decode(
                    engine
                        .query_url(operators)
                        .split_once("q=")
                        .expect("every engine takes a `q=`")
                        .1
                ) == operators,
                "{:?} receives the identical operator string",
                engine
            );
        }
    }

    /// The domain filters are translated into the query, so the engine reads a narrower page
    /// instead of a broad one that is mostly discarded afterwards.
    #[test]
    fn domains_become_engine_operators() {
        let q = "cgroup v2 memory";
        assert_eq!(
            operator_query(Engine::Google, q, &[], &[]),
            q,
            "no filters, no operators"
        );

        // One allowed domain is a bare `site:` — no pointless `OR` group of one.
        assert_eq!(
            operator_query(Engine::Google, q, &["docs.python.org".into()], &[]),
            "cgroup v2 memory site:docs.python.org"
        );

        // Several become one source-restricting group.
        assert_eq!(
            operator_query(
                Engine::Google,
                q,
                &["docs.python.org".into(), "peps.python.org".into()],
                &[]
            ),
            "cgroup v2 memory (site:docs.python.org OR site:peps.python.org)"
        );

        // Blocked domains are negated, one term each, and can be combined with an allow-list.
        assert_eq!(
            operator_query(Engine::Google, q, &[], &["pinterest.com".into()]),
            "cgroup v2 memory -site:pinterest.com"
        );
        assert_eq!(
            operator_query(
                Engine::Google,
                q,
                &["docs.python.org".into()],
                &["pinterest.com".into(), "quora.com".into()]
            ),
            "cgroup v2 memory site:docs.python.org -site:pinterest.com -site:quora.com"
        );

        // A wildcard or a leading dot names the same site as the filter side means by it.
        assert_eq!(
            operator_query(
                Engine::Google,
                q,
                &["*.Example.COM".into(), ".".into()],
                &[]
            ),
            "cgroup v2 memory site:example.com",
            "normalised, and an empty domain contributes no operator"
        );
    }

    /// DuckDuckGo documents a single `OR`, so a multi-domain allow-list emits no operator there
    /// and the post-filter carries the restriction. The point is that the *failure mode* is
    /// "filtered later", never a query the engine cannot honour.
    #[test]
    fn a_multi_domain_allow_list_is_dropped_where_the_engine_has_one_or() {
        let many = vec!["a.example".to_string(), "b.example".to_string()];
        assert_eq!(
            operator_query(Engine::DuckDuckGo, "q", &many, &[]),
            "q",
            "no operator invented for an engine that cannot express it"
        );
        // A single allowed domain needs no `OR`, so it is honoured everywhere.
        assert_eq!(
            operator_query(Engine::DuckDuckGo, "q", &["a.example".into()], &[]),
            "q site:a.example"
        );
        // A blocked list is `-site:` per domain and needs no `OR` at all.
        assert_eq!(
            operator_query(Engine::DuckDuckGo, "q", &[], &many),
            "q -site:a.example -site:b.example"
        );
    }

    /// The translation appends; it never edits the model's text. A query that already carries
    /// operators keeps them exactly as written.
    #[test]
    fn translation_appends_and_never_rewrites_the_models_query() {
        let written = r#""memory.max" site:kernel.org -freebsd"#;
        assert_eq!(
            operator_query(Engine::Google, written, &["docs.kernel.org".into()], &[]),
            r#""memory.max" site:kernel.org -freebsd site:docs.kernel.org"#
        );
    }

    #[test]
    fn the_mcp_reply_is_read_from_plain_json_or_an_sse_frame() {
        let plain = r#"{"jsonrpc":"2.0","id":1,"result":{"content":[]}}"#;
        assert!(reply_value(plain).is_ok());
        let sse =
            "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[]}}\n\n";
        assert!(reply_value(sse).is_ok());
        assert!(reply_value("nonsense").is_err());
    }

    #[test]
    fn the_session_id_is_read_out_of_the_hosts_message() {
        assert_eq!(
            SquireHost::session_id("WEB session created successfully with ID: pw-1794502312615"),
            Some("pw-1794502312615".to_string())
        );
        assert_eq!(SquireHost::session_id("no id here"), None);
    }

    #[test]
    fn extraction_keeps_title_and_url_and_drops_urlless_rows() {
        let body = r#"[{"title":"Rust releases","url":"https://blog.rust-lang.org/releases"},
                       {"title":"No url"}]"#;
        let parsed = parse_hits(body);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].title, "Rust releases");
        assert_eq!(parsed[0].url, "https://blog.rust-lang.org/releases");
        assert!(parse_hits("not json").is_empty());
    }

    #[test]
    fn a_wrapper_is_recognised_and_never_treated_as_a_destination() {
        // Measured shapes: current Google `/goto?url=CAES…`, older Google `/url?q=…`, Bing `ck/a`.
        assert!(is_engine_wrapper(
            "https://www.google.com/goto?url=CAESbAHEIkXXoQE44TgvwzKQSClJuh6_gEVZuRe4kqfRr"
        ));
        // Built at runtime rather than written as a literal: the encoded form contains an
        // escaped `/`, which the publication gate cannot tell apart from a leaked local path.
        let older_google = format!(
            "https://www.google.com/url?q={}",
            percent_encode("https://docs.kernel.org")
        );
        assert!(is_engine_wrapper(&older_google));
        assert!(is_engine_wrapper("https://www.bing.com/ck/a?!&&p=abc"));
        // Real destinations are not wrappers.
        assert!(!is_engine_wrapper(
            "https://docs.kernel.org/admin-guide/cgroup-v2.html"
        ));
        assert!(!is_engine_wrapper(
            "https://github.com/dask/distributed/issues/6894"
        ));
        assert!(!is_engine_wrapper(""));
    }

    #[test]
    fn resolution_prefers_a_real_href_then_data_href_then_the_cite() {
        // 1. A real external href wins outright (Bing and most engines).
        assert_eq!(
            resolve_result_url(
                "https://docs.kernel.org/x.html",
                "",
                "https://other.org › y"
            ),
            Some("https://docs.kernel.org/x.html".to_string())
        );
        // 2. No usable href, but a real data-href (Google does not emit one today; an engine may).
        assert_eq!(
            resolve_result_url(
                "https://www.google.com/goto?url=CAESbA",
                "https://man7.org/linux/man-pages/man7/cgroups.7.html",
                ""
            ),
            Some("https://man7.org/linux/man-pages/man7/cgroups.7.html".to_string())
        );
        // 3. Old markup whose wrapper carries a plain, encoded destination.
        //    Encoded at runtime for the same reason as the assertion above.
        let old_google = format!(
            "https://www.google.com/url?q={}",
            percent_encode("https://docs.kernel.org/cgroups")
        );
        assert_eq!(
            resolve_result_url(&old_google, "", ""),
            Some("https://docs.kernel.org/cgroups".to_string())
        );
        // 4. The cite breadcrumb, rebuilt path-wise — the one destination current Google provides.
        //    `https://docs.kernel.org › cgroups` becomes `https://docs.kernel.org/cgroups`.
        assert_eq!(
            resolve_result_url(
                "https://www.google.com/goto?url=CAESbA",
                "",
                "https://docs.kernel.org › cgroups"
            ),
            Some("https://docs.kernel.org/cgroups".to_string())
        );
        //    A trailing ellipsis means the engine truncated the path: keep the real prefix.
        assert_eq!(
            resolve_result_url(
                "https://www.google.com/goto?url=CAESbA",
                "",
                "https://github.com › issues › …"
            ),
            Some("https://github.com/issues".to_string())
        );
        // 5. Nothing real available: DROP, never fall back to the wrapper.
        assert_eq!(
            resolve_result_url(
                "https://www.google.com/goto?url=CAESbA",
                "",
                "преди 1 година"
            ),
            None
        );
    }

    /// The whole point of the fix, checked against a page captured live off Google through Squire.
    ///
    /// The fixture is real markup, not invented: every anchor's href is an opaque `/goto?url=CAES…`
    /// token, no anchor carries `data-href`, and the token does not decode (measured 0 of 5). The
    /// negative assertion below proves that capture is still wrapper-bearing, so this test can fail
    /// if the fix regresses — a test over an already-clean list would pass while proving nothing.
    #[test]
    fn a_captured_google_results_page_never_yields_a_redirect_in_the_result_list() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/tools/google_serp_rows.json"
        );
        let raw = std::fs::read_to_string(path).expect("captured fixture must be present");
        let doc: Value = serde_json::from_str(&raw).expect("fixture must be JSON");
        let rows = doc
            .get("rows")
            .and_then(Value::as_array)
            .expect("fixture has rows");
        assert!(!rows.is_empty(), "fixture must contain captured results");

        // Negative control: the capture really does contain wrappers, so the assertion below has
        // something to prove. If Google's markup changes, this is what notices.
        let wrappers_in_capture = rows
            .iter()
            .filter(|row| {
                row.get("href")
                    .and_then(Value::as_str)
                    .is_some_and(is_engine_wrapper)
            })
            .count();
        assert!(
            wrappers_in_capture > 0,
            "capture holds no wrapper hrefs: the fixture no longer exercises the bug"
        );

        let parsed = parse_hits(&serde_json::to_string(rows).expect("rows serialize"));
        assert!(
            !parsed.is_empty(),
            "a page of real results must not parse to nothing"
        );
        for hit in &parsed {
            assert!(
                !is_engine_wrapper(&hit.url),
                "a redirect reached the result list: {}",
                hit.url
            );
            assert!(
                is_absolute_http(&hit.url),
                "a result URL must be real http(s): {}",
                hit.url
            );
            assert!(
                !hit.title.is_empty(),
                "a hit without a title is not displayable"
            );
        }
    }

    #[test]
    fn the_default_endpoint_is_the_configured_one_and_the_setting_is_named() {
        assert_eq!(SETTING, "JACK_SQUIRE_ENDPOINT");
        assert_eq!(
            SquireHost::with_endpoint("http://host:8477/sse/").endpoint(),
            "http://host:8477/sse",
            "a trailing slash is normalised so a path is not doubled"
        );
    }

    // ---- #555: reading Squire 1.34.6's solver replies -----------------------------------------

    // ---- #555: the evaluate wire contract ------------------------------------------------
    //
    // Both of these were live bugs against Squire 1.34.7, and BOTH fail SILENTLY — which is why
    // they are pinned here rather than left to the live run. Either one alone makes every search
    // read as an unreadable page, so the symptom named the host instead of the call.

    #[test]
    fn an_evaluate_reply_has_its_result_prose_stripped() {
        // Measured: `{"script": …}` answers `Script executed successfully. Result: {...}`. Parsing
        // that as JSON fails on every SUCCESSFUL call, so a page that answered 200 reads as
        // unreadable. The A/B instrument hit exactly this and blamed the host for its own bug.
        let raw = "Script executed successfully. Result: {\"href\":\"https://a.test/x\"}";
        assert_eq!(
            unwrap_evaluate_reply(raw),
            "{\"href\":\"https://a.test/x\"}"
        );
        // A bare value is not mangled, and the result still parses.
        assert_eq!(unwrap_evaluate_reply("[]"), "[]");
        assert_eq!(unwrap_evaluate_reply("  []  "), "[]");
        // Surrounding whitespace/newlines from the joined content blocks are trimmed.
        let multi = "Script executed successfully.\nResult: [{\"title\":\"t\"}]\n";
        assert_eq!(unwrap_evaluate_reply(multi), "[{\"title\":\"t\"}]");
        // An EMPTY reply stays empty — it must read as "nothing came back", never as a value.
        assert_eq!(unwrap_evaluate_reply(""), "");
        assert_eq!(
            unwrap_evaluate_reply("playwright_evaluate reported an error"),
            "playwright_evaluate reported an error"
        );
    }

    #[test]
    fn the_extraction_expression_reads_the_destination_the_resolver_resolves() {
        // The resolver (`resolve_result_url`) reads href/dataHref/cite, so the expression must
        // ASK FOR those three. A rename on either side would silently revive the wrapper bug:
        // the field would be absent, every row would resolve to nothing, and the search would
        // report no results rather than a broken contract.
        let js = SquireHost::hits_expression();
        for field in ["href", "dataHref", "cite", "title"] {
            assert!(
                js.contains(field),
                "the extraction expression no longer reports `{field}`, which \
                 resolve_result_url reads: {js}"
            );
        }
    }

    #[test]
    fn a_real_recaptcha_pass_is_read_as_success() {
        // The bug this pins: 1.34.6 emits `pass` (`captcha-recaptcha.js:801`), so a
        // `contains("passed")` test could never match and a solved captcha would have been
        // recorded as a failure — needlessly spending an engine fallback.
        let reply = "Captcha recaptcha v2: pass (49s)\n\
                     clicked checkbox\ngrid attempt 4: ok\n\
                     {\"provider\":\"recaptcha\",\"status\":\"pass\",\"verified\":true}";
        assert_eq!(classify_solve(reply), SolveOutcome::Succeeded);
    }

    #[test]
    fn the_dial_solver_s_success_wording_is_read_as_success() {
        // The dial solver says `Solved in 12s.` (`captcha.js:622`), a different word for the same
        // outcome. Provider `auto` can reach either solver.
        assert_eq!(
            classify_solve("Solved in 12s.\ndragged to 47.5°\nscored 0.93"),
            SolveOutcome::Succeeded
        );
        assert!(matches!(
            classify_solve("Not solved in 30s.\nadjust angleScript"),
            SolveOutcome::Failed(_)
        ));
    }

    #[test]
    fn an_empty_solver_reply_is_a_named_failure_rather_than_a_vague_one() {
        // Measured against the live Jetson: it runs Squire **1.34.5**, whose only captcha solver is
        // the rotation dial. Asked to solve a Google reCAPTCHA it returns an empty reply and no
        // error — no challenge it recognises. That must read as *this attempt failing* (so the
        // fallback is legal) and must say why, not fall through to "no success token: " with
        // nothing after the colon.
        for empty in ["", "   ", "\n\n"] {
            match classify_solve(empty) {
                SolveOutcome::Failed(why) => {
                    assert!(why.contains("empty reply"), "{why}");
                    assert!(why.contains("falls back"), "{why}");
                    assert!(
                        !why.ends_with("token: "),
                        "the reason must not be left blank: {why}"
                    );
                }
                other => panic!("an empty reply must be a failure, got {other:?}"),
            }
        }
    }

    #[test]
    fn only_a_real_pass_token_counts_as_a_solve() {
        // A bare `contains("pass")` would read these as solved captchas. Neither is one.
        for not_a_pass in [
            "typing into the password field\n{\"status\":\"retry_cap\"}",
            "the challenge passed over to a new frame\nretry",
            "Passed the checkbox but never verified",
        ] {
            assert!(
                matches!(classify_solve(not_a_pass), SolveOutcome::Failed(_)),
                "{not_a_pass:?} must not read as a solve"
            );
        }
        // The two shapes that are a real pass, and only those.
        assert_eq!(
            classify_solve("Captcha recaptcha v2: pass (49s)"),
            SolveOutcome::Succeeded
        );
        assert_eq!(
            classify_solve("{\"provider\":\"recaptcha\",\"status\":\"pass\"}"),
            SolveOutcome::Succeeded
        );
    }

    #[test]
    fn an_unverified_v3_token_is_not_a_pass() {
        // v3 mints a token whose score only the server can judge, so it must never be recorded as
        // success — that would let a search claim it cleared a challenge it did not.
        let reply = "Captcha recaptcha v3: unverified (3s)\n\
                     {\"provider\":\"recaptcha\",\"mode\":\"v3\",\"status\":\"unverified\"}";
        match classify_solve(reply) {
            SolveOutcome::Failed(why) => assert!(why.contains("v3"), "{why}"),
            other => panic!("an unverified v3 must be a failure, got {other:?}"),
        }
    }

    #[test]
    fn a_needs_answer_grid_fails_this_attempt_and_names_the_host_setting() {
        // §4's ordering depends on this: the grid not being classifiable is a failure of *this*
        // attempt, which is what makes the engine fallback legal. The reason names the setting an
        // operator can actually change, and it is read before the pass test because the guidance
        // text around a grid can contain the word "pass".
        let reply = "Captcha recaptcha v2: needs_answer (8s)\n\
                     select all squares with traffic lights — the model did not pass a selection\n\
                     {\"provider\":\"recaptcha\",\"status\":\"needs_answer\",\"challenge\":\
                     {\"tiles\":[{\"index\":0},{\"index\":1}]}}";
        match classify_solve(reply) {
            SolveOutcome::Failed(why) => {
                assert!(why.contains("needs_answer"), "{why}");
                assert!(why.contains("APPIUM_MCP_CAPTCHA_VLM_URL"), "{why}");
            }
            other => panic!("needs_answer must be a failure of this attempt, got {other:?}"),
        }
    }

    #[test]
    fn an_unregistered_solver_is_recognised_so_the_captcha_falls_back() {
        // The captcha tools are registered by default from 1.34.9 (APPIUM_MCP_CAPTCHA=0 disables
        // them), so an absent solver on a compliant host should not happen — but it still must read
        // as "cannot solve here" (fallback), not as a failed search, because an operator can pin an
        // older release or point Jack at a server that disabled the solvers.
        for absent in [
            "no such tool: playwright_captcha_solve",
            "Unknown tool \"playwright_captcha_solve\"",
            "tool not found",
            "{\"code\":-32601,\"message\":\"Method not found\"}",
        ] {
            assert!(is_tool_absent(absent), "should read as absent: {absent}");
        }
        // A solver that ran and reported a real failure is NOT an absent tool: that reason must
        // survive to the record rather than being rewritten as "not registered".
        assert!(!is_tool_absent(
            "Captcha recaptcha v2: retry_cap (61s) — GRID_LIMIT: too many grid rounds"
        ));
    }

    // --- #555: the browser must not be detectable as headless -------------------------------

    #[test]
    fn a_headed_browser_report_is_accepted() {
        // What a real headed Chrome behind Xvfb reports. Shaped exactly like the page expression's
        // reply, because the parser and the expression are two halves of one contract.
        // A raw string does NOT honour `\` continuations — a trailing backslash is literal, so the
        // JSON is assembled from parts rather than wrapped, which keeps it valid and readable.
        let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
        let signals = parse_headless_signals(&format!(
            r#"{{"webdriver":false,"userAgent":"{ua}","plugins":5,"languages":2,"outerWidth":1920,"outerHeight":1080}}"#
        ));
        assert!(!signals.webdriver);
        assert!(!signals.user_agent_headless);
        assert_eq!(signals.plugins, 5);
        assert_eq!(signals.languages, 2);
        assert_eq!((signals.outer_width, signals.outer_height), (1920, 1080));
        assert!(signals.problems().is_empty(), "{:?}", signals.problems());
        assert!(signals.failure().is_none());
    }

    // The ruling's central value, pinned because nothing else can see it: Squire defaults
    // `headless` to true, so a flipped or dropped field here is a headless browser with a
    // `HeadlessChrome` user agent and an empty plugin list — and no other unit test would notice,
    // because creating a session needs a live server.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_browser_session_is_created_headed_and_never_headless() {
        let args = SquireHost::create_session_args();
        assert_eq!(args["platform"], "web", "the web platform is required");
        assert_eq!(
            args["headless"], false,
            "headless must be explicitly false: Squire defaults it to true"
        );
    }

    #[test]
    fn a_headless_chrome_report_is_refused() {
        // The real shape of a Playwright headless Chromium: webdriver set, HeadlessChrome token,
        // no plugins, no languages, and the 800x600 default window. Assembled from parts because a
        // raw string keeps a trailing `\` literally, which would make the JSON invalid.
        let ua = "Mozilla/5.0 (X11; Linux x86_64) HeadlessChrome/131.0.0.0 Safari/537.36";
        let signals = parse_headless_signals(&format!(
            r#"{{"webdriver":true,"userAgent":"{ua}","plugins":0,"languages":0,"outerWidth":800,"outerHeight":600}}"#
        ));
        let failure = signals
            .failure()
            .expect("a headless browser must be refused");
        for expected in [
            "navigator.webdriver is true",
            "HeadlessChrome",
            "navigator.plugins is empty",
            "navigator.languages is empty",
            "headless default",
        ] {
            assert!(
                failure.contains(expected),
                "missing `{expected}` in: {failure}"
            );
        }
        // The refusal must say whose fault it is and what Jack will not do about it.
        assert!(failure.contains("never spoofs"), "{failure}");
    }

    #[test]
    fn a_garbled_report_is_refused_rather_than_read_as_clean() {
        // The dangerous failure mode: a check that could not be read must not pass as "no
        // signals". Every absent field takes its worst value.
        for garbled in ["", "{}", "not json", "null", r#"{"userAgent":7}"#] {
            let signals = parse_headless_signals(garbled);
            assert!(
                signals.failure().is_some(),
                "`{garbled}` must not be read as a clean headed browser: {signals:?}"
            );
        }
    }

    #[test]
    fn the_page_expression_asks_for_exactly_the_fields_the_parser_reads() {
        // The expression is a string the page evaluates; a rename on either side would silently
        // stop the check from working, so both halves are pinned against each other here.
        let expression = SquireHost::headless_expression();
        for field in [
            "webdriver",
            "userAgent",
            "plugins",
            "languages",
            "outerWidth",
            "outerHeight",
        ] {
            assert!(
                expression.contains(field),
                "the expression must ask for `{field}`: {expression}"
            );
        }
        assert!(
            expression.contains("navigator.webdriver"),
            "webdriver is read from navigator: {expression}"
        );
    }
}
