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

/// The default Squire endpoint: the tunnel port the laptop dials (Squire binds loopback on the
/// Jetson, so a forwarded port is the remote path — #559 note 28972 item 5).
pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:18477/sse";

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

        let mut record: Vec<Attempt> = Vec::new();
        // Why an earlier engine was abandoned, for the sentence the model reads (§4.4).
        let mut abandoned: Option<(Engine, String)> = None;

        let mut chosen: Option<(Engine, Vec<Hit>)> = None;

        for (index, engine) in WebSearch::engines().into_iter().enumerate() {
            let fallback = index > 0;
            if let Some(wait) = self.pace.charge(engine) {
                Self::log_record(&record);
                return Outcome::error(Pace::refusal(engine, wait));
            }
            match self.host.search(engine, query).await {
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
                            match self.host.search(engine, query).await {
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
                    // §7: the endpoint, the setting that changes it, and the transport error.
                    Self::log_record(&record);
                    return Outcome::error(format!(
                        "WebSearch: could not reach Squire at {} ({detail}). Set {SETTING} to a \
                         reachable Squire endpoint (default {DEFAULT_ENDPOINT}).",
                        self.host.endpoint()
                    ));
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
#[derive(Debug, Clone)]
pub struct SquireHost {
    endpoint: String,
    /// See [`SquireHost::session`]: Squire's web tools address the server's *active* session. One
    /// session is carried for the life of the host and reused by every call, so the page a search
    /// opened is still in front of the solver when it is asked to solve that page's captcha.
    #[cfg(feature = "webfetch")]
    session: Arc<Mutex<Option<String>>>,
    /// The picker consulted for a `needs_answer` grid, when one is wired and the Hunch flag is on.
    /// `None` is the shipping state: with no picker, a grid is a fallback, exactly as §4 allows.
    #[cfg(any(feature = "webfetch", test))]
    picker: Option<Arc<dyn TilePicker>>,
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
/// Squire's captcha solver. Absent from the committed roster and registered only with
/// `APPIUM_MCP_CAPTCHA=1` on the host — so calling it is the **attempt**, and a "no such tool"
/// answer is the attempt's recorded failure, exactly as the operator's ruling allows.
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
/// The statuses are the solver's own, taken from the 1.34.6 source rather than guessed:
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
/// The captcha tools are opt-in on the Squire server (`APPIUM_MCP_CAPTCHA=1`), so "no such tool" is
/// an expected answer on a default host, not a fault in this call. The MCP layer spells it several
/// ways depending on transport — a JSON-RPC `-32601`, or a plain "not found"/"unknown tool" message
/// — so all of them are matched, and the caller turns the case into a fallback.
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

/// A captcha image grid the solver captured but could not classify — the `needs_answer` reply.
///
/// It is the second chance the operator's #555 ruling describes: instead of falling back the moment
/// the host's own vision step declines, the grid and its tile boxes come back here, and a model that
/// **actually sees images** can pick the tiles and the solve can be retried once.
#[cfg(any(feature = "webfetch", test))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GridChallenge {
    /// The grid image exactly as Squire returned it (a `data:` URL), passed back verbatim.
    pub image: String,
    /// The instruction above the grid ("select all squares with traffic lights").
    pub prompt: String,
    /// The **real** tile indices, row-major, as the solver emitted them (`challenge.tiles[].index`).
    ///
    /// This is not `0..tiles.len()`: Squire skips a tile it cannot measure (`captcha-recaptcha.js`
    /// `if (!b) continue`), so a row's indices can skip a value. It hands the caller's `tiles`
    /// straight to the page as the indices to press, and its own vision path maps a *position* back
    /// through `challenge.tiles[k].index` first — so a position passed as an index would press the
    /// wrong square. Keeping the emitted indices here removes that whole class of error.
    pub tiles: Vec<u32>,
}

/// Who answers a [`GridChallenge`] — the picker seam, and the only thing a test has to fake.
///
/// It is a trait rather than a call into the judge so that this crate keeps its dependency
/// direction: `jack-tools` never depends on the dynamic-memory layer, which is where the judge
/// lives. The production wiring plugs a picker in; with none plugged in, a grid is a fallback.
///
/// **Implementing this is not enough to enable it.** The picker is consulted only when the
/// `JACK_WEBSEARCH_HUNCH_PICK` flag is set (§10.2 rule 1, off by default) *and* the configured model
/// has been detected as able to see images. A model that cannot must still search successfully, so
/// the absent/undetermined capability takes the plain path silently.
///
/// **What does not exist yet, stated plainly:** Jack's provider adapters cannot send an image to a
/// model (`crates/jack-provider/src/openai.rs:231` refuses a non-text tool-result block by name,
/// and the local adapter passes image blocks through only when they already exist). So no
/// production picker can be wired until that mechanism lands; this seam is what it will plug into,
/// and until then every grid challenge takes the fallback. It is not a placeholder for a detection
/// that was faked — it is the honest state.
#[cfg(any(feature = "webfetch", test))]
pub trait TilePicker: Send + Sync + std::fmt::Debug {
    /// Pick the tiles to press for `grid`, or `None` when the model declines or cannot see it.
    ///
    /// The values are **grid indices** (from [`GridChallenge::tiles`]), not positions in the reply
    /// array: they are passed to the solver verbatim, which presses exactly those. A picker may
    /// return any subset, including an empty one — the caller treats nothing-picked as a decline.
    fn pick(&self, grid: &GridChallenge) -> Option<Vec<u32>>;
}

/// Recover a [`GridChallenge`] from a `needs_answer` reply.
///
/// Squire appends its payload as pretty-printed JSON after the log (`captcha-recaptcha.js:800`), so
/// the challenge is read from the last object in the text that carries `challenge.tiles`. Returning
/// `None` — a reply that does not carry one — is the caller's cue to fall back rather than retry.
#[cfg(any(feature = "webfetch", test))]
#[must_use]
pub fn parse_grid_challenge(text: &str) -> Option<GridChallenge> {
    for (index, _) in text.match_indices('{') {
        let Ok(value) = serde_json::from_str::<Value>(&text[index..]) else {
            continue;
        };
        let Some(challenge) = value.get("challenge") else {
            continue;
        };
        let Some(tiles) = challenge.get("tiles").and_then(Value::as_array) else {
            continue;
        };
        // The solvers's own `index` field is the value it presses, so it is carried through as-is
        // rather than reconstructed from the array position (which skips a tile it could not box).
        let tiles: Vec<u32> = tiles
            .iter()
            .filter_map(|tile| {
                let index = tile.get("index").and_then(Value::as_u64)?;
                u32::try_from(index).ok()
            })
            .collect();
        // No usable index means nothing can be pressed, so this is not a recoverable challenge:
        // the caller falls back rather than retrying a selection it cannot express.
        if tiles.is_empty() {
            return None;
        }
        return Some(GridChallenge {
            image: challenge
                .get("image")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            prompt: challenge
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            tiles,
        });
    }
    None
}

/// Whether the search picker's own flag is set (`JACK_WEBSEARCH_HUNCH_PICK`, §10.2 rule 1).
///
/// The flag is the dynamic-memory layer's (`jack-dynmem/src/search_pick.rs:56`), and it is read
/// here by name rather than by depending on that crate, which would invert the dependency graph.
/// Off unless explicitly enabled: `1`/`true`/`yes`, anything else (including unset) is off.
#[cfg(any(feature = "webfetch", test))]
#[must_use]
pub fn hunch_pick_enabled() -> bool {
    std::env::var("JACK_WEBSEARCH_HUNCH_PICK")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            )
        })
        .unwrap_or(false)
}

impl SquireHost {
    /// The host for the configured endpoint.
    #[must_use]
    pub fn from_env() -> Self {
        let configured = std::env::var(SETTING)
            .ok()
            .filter(|value| !value.trim().is_empty());
        Self {
            endpoint: configured
                .unwrap_or_else(|| DEFAULT_ENDPOINT.to_string())
                .trim_end_matches('/')
                .to_string(),
            #[cfg(feature = "webfetch")]
            session: Arc::new(Mutex::new(None)),
            #[cfg(any(feature = "webfetch", test))]
            picker: None,
        }
    }

    /// A host pinned to `endpoint` (the configuration seam).
    #[must_use]
    #[cfg(test)]
    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        Self {
            endpoint: endpoint.into().trim_end_matches('/').to_string(),
            #[cfg(feature = "webfetch")]
            session: Arc::new(Mutex::new(None)),
            #[cfg(any(feature = "webfetch", test))]
            picker: None,
        }
    }

    /// The same host, consulting `picker` for a `needs_answer` grid (the production wiring seam).
    ///
    /// Nothing calls this in the shipped binary yet — no provider adapter can send an image, so
    /// there is no picker to wire until that lands. It exists so the wiring is a one-line change at
    /// that point, and the tests use it to prove the retry path behaves.
    #[must_use]
    #[cfg(test)]
    pub fn with_picker(mut self, picker: Arc<dyn TilePicker>) -> Self {
        self.picker = Some(picker);
        self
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

    /// The extraction expression: the result anchors' link text and resolved URLs.
    #[cfg(feature = "webfetch")]
    fn hits_expression() -> &'static str {
        "Array.from(document.querySelectorAll('a h3')).slice(0, 200).map(h => ({ \
          title: h.textContent || '', url: (h.closest('a') || {}).href || '' }))"
    }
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

#[cfg(feature = "webfetch")]
impl SquireHost {
    /// One JSON-RPC request over the MCP HTTP framing, returning its `result`.
    async fn rpc(
        &self,
        client: &reqwest::Client,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let frame = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let response = client
            .post(&self.endpoint)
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
    async fn new_session(&self, client: &reqwest::Client) -> Result<String, String> {
        let text = self
            .call_tool(client, TOOL_CREATE_SESSION, json!({ "sessionType": "WEB" }))
            .await?;
        Self::session_id(&text)
            .ok_or_else(|| format!("{TOOL_CREATE_SESSION} returned no session id: {text}"))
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
    async fn evaluate(
        &self,
        client: &reqwest::Client,
        session: &str,
        expression: &str,
    ) -> Result<String, String> {
        self.call_tool(
            client,
            TOOL_EVALUATE,
            json!({ "sessionId": session, "expression": expression }),
        )
        .await
    }

    /// Answer a captured grid once and re-solve, or `None` when that is not possible.
    ///
    /// `None` covers every honest reason to give up: the reply carried no recoverable challenge, the
    /// picker declined, or the re-solve did not pass — the caller then keeps the original failure, so
    /// the record still says the attempt failed and §4's fallback stays legal.
    #[cfg(feature = "webfetch")]
    async fn retry_grid(
        &self,
        client: &reqwest::Client,
        picker: &Arc<dyn TilePicker>,
        text: &str,
        rounds: u32,
    ) -> Option<SolveOutcome> {
        let grid = parse_grid_challenge(text)?;
        let tiles = picker.pick(&grid)?;
        if tiles.is_empty() {
            return None;
        }
        let reply = self
            .call_tool(
                client,
                TOOL_CAPTCHA_SOLVE,
                json!({
                    "provider": "auto",
                    "maxAttempts": rounds,
                    "tiles": tiles,
                }),
            )
            .await
            .ok()?;
        match classify_solve(&reply) {
            SolveOutcome::Succeeded => Some(SolveOutcome::Succeeded),
            SolveOutcome::Failed(_) => None,
        }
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
    /// Three things here are measured facts about Squire 1.34.6, not styling:
    ///
    /// 1. **`provider: "auto"`** is passed explicitly (it is also the default) so the solver
    ///    dispatches on what is actually on the page: a Google reCAPTCHA widget goes to the
    ///    reCAPTCHA solver, and a rotation dial to the dial solver when `dial` is supplied. No
    ///    provider is hardcoded, because this side does not know which challenge it is looking at.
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
        match first {
            Ok(text) => {
                let outcome = classify_solve(&text);
                // The one second chance (§4, operator ruling for #555): a grid the host could not
                // classify comes back with its image and tile boxes, and a model that really sees
                // images may pick the tiles. Only behind the Hunch flag, and only with a picker
                // wired — otherwise this is exactly the fallback it would have been anyway.
                if matches!(&outcome, SolveOutcome::Failed(reason) if reason.contains("needs_answer"))
                {
                    if let Some(picker) = &self.picker {
                        if hunch_pick_enabled() {
                            if let Some(retried) = self
                                .retry_grid(&client, picker, &text, CAPTCHA_ROUNDS)
                                .await
                            {
                                return retried;
                            }
                        }
                    }
                }
                outcome
            }
            Err(reason) => SolveOutcome::Failed(if is_tool_absent(&reason) {
                // The captcha tools register only when APPIUM_MCP_CAPTCHA=1 is set on the Squire
                // server. An unregistered solver means "this host cannot solve a captcha", which
                // is a failure of *this attempt* — so the search falls back to another engine
                // rather than failing. Said plainly, with the setting that fixes it.
                "the host has no captcha solver registered (the captcha tools appear only when \
                 APPIUM_MCP_CAPTCHA=1 is set on the Squire server) — treating the captcha as \
                 unsolvable on this host and falling back"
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
        self.endpoint.clone()
    }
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
        .map(|row| Hit {
            title: row
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            url: row
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            snippet: row
                .get("snippet")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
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
    fn the_default_endpoint_is_the_configured_one_and_the_setting_is_named() {
        assert_eq!(SETTING, "JACK_SQUIRE_ENDPOINT");
        assert_eq!(
            SquireHost::with_endpoint("http://host:8477/sse/").endpoint(),
            "http://host:8477/sse",
            "a trailing slash is normalised so a path is not doubled"
        );
        assert!(DEFAULT_ENDPOINT.starts_with("http://"));
    }

    // ---- #555: reading Squire 1.34.6's solver replies -----------------------------------------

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
        // The captcha tools only register under APPIUM_MCP_CAPTCHA=1. A default host must read as
        // "cannot solve here" (fallback), not as a failed search.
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

    #[test]
    fn a_captured_grid_is_recovered_from_the_solver_payload() {
        // `needs_answer` carries the tiles so the caller can answer them; that is the second
        // chance #555's ruling describes.
        let reply = "Captcha recaptcha v2: needs_answer (8s)\n\
                     log line\n\
                     {\"provider\":\"recaptcha\",\"status\":\"needs_answer\",\"challenge\":\
                     {\"image\":\"data:image/png;base64,AAAA\",\"prompt\":\"traffic lights\",\
                     \"tiles\":[{\"index\":0},{\"index\":1},{\"index\":2},{\"index\":3}]}}";
        let grid = parse_grid_challenge(reply).expect("a recoverable grid");
        assert_eq!(grid.tiles.len(), 4);
        assert_eq!(grid.tiles, vec![0, 1, 2, 3]);
        assert_eq!(grid.prompt, "traffic lights");
        assert_eq!(grid.image, "data:image/png;base64,AAAA");
        // A reply with no such payload means "fall back", not "retry blindly".
        assert!(parse_grid_challenge("Captcha recaptcha v2: retry_cap (61s)").is_none());
    }

    #[test]
    fn a_skipped_tile_keeps_its_emitted_index_rather_than_its_position() {
        // Squire skips a tile it cannot measure, so the emitted indices can skip a value. It presses
        // the caller's `tiles` verbatim, and its own vision path maps a position through
        // `challenge.tiles[k].index` first — so passing a position here would press the wrong
        // square. The recovered indices must be the solver's, not `0..len`.
        let reply = "Captcha recaptcha v2: needs_answer (8s)\n\
                     {\"status\":\"needs_answer\",\"challenge\":{\"image\":\"data:,\",\
                     \"prompt\":\"buses\",\"tiles\":[{\"index\":0},{\"index\":3},{\"index\":4}]}}";
        let grid = parse_grid_challenge(reply).expect("a recoverable grid");
        assert_eq!(grid.tiles.len(), 3);
        assert_eq!(
            grid.tiles,
            vec![0, 3, 4],
            "the solver's own indices, not the array positions 0,1,2"
        );
        assert!(!grid.tiles.is_empty());
        // A challenge whose tiles carry no index is not answerable, so it is not recovered.
        assert!(parse_grid_challenge(
            "{\"challenge\":{\"image\":\"data:,\",\"prompt\":\"x\",\"tiles\":[{},{}]}}"
        )
        .is_none());
    }

    #[test]
    fn the_hunch_picker_is_off_unless_its_flag_says_on() {
        let flag = "JACK_WEBSEARCH_HUNCH_PICK";
        for off in [None, Some(""), Some("0"), Some("no"), Some("off")] {
            match off {
                None => std::env::remove_var(flag),
                Some(value) => std::env::set_var(flag, value),
            }
            assert!(!hunch_pick_enabled(), "should be off for {off:?}");
        }
        for on in ["1", "true", "yes", "on"] {
            std::env::set_var(flag, on);
            assert!(hunch_pick_enabled(), "should be on for {on:?}");
        }
        std::env::remove_var(flag);
    }

    // ---- #555: the grid second chance, proven through the seam --------------------------------

    /// A picker that answers with a fixed selection, and records that it was asked.
    #[derive(Debug)]
    struct FixedPicker {
        answer: Option<Vec<u32>>,
        asked: std::sync::atomic::AtomicUsize,
    }

    impl TilePicker for FixedPicker {
        fn pick(&self, grid: &GridChallenge) -> Option<Vec<u32>> {
            assert_eq!(
                grid.tiles,
                vec![0, 1, 2, 3],
                "the picker sees the real tiles"
            );
            self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.answer.clone()
        }
    }

    #[test]
    fn the_picker_seam_is_wired_and_the_flag_gates_it() {
        // Proves the seam carries a challenge from `parse_grid_challenge` to a picker and back,
        // which is what a production picker will plug into once an adapter can send an image.
        // What this does NOT prove is that any such picker exists: none can, until Jack's provider
        // can send an image, and the flag stays off by default so a grid means a fallback.
        let grid = parse_grid_challenge(
            "Captcha recaptcha v2: needs_answer (8s)\n\
             {\"status\":\"needs_answer\",\"challenge\":{\"image\":\"data:,\",\
             \"prompt\":\"traffic lights\",\"tiles\":[{\"index\":0},{\"index\":1},\
             {\"index\":2},{\"index\":3}]}}",
        )
        .expect("a recoverable grid");
        let picker = Arc::new(FixedPicker {
            answer: Some(vec![0, 2]),
            asked: std::sync::atomic::AtomicUsize::new(0),
        });
        let host = SquireHost::with_endpoint("http://host:8477/sse").with_picker(picker.clone());
        assert!(host.picker.is_some(), "the picker is carried on the host");
        assert_eq!(host.picker.as_ref().unwrap().pick(&grid), Some(vec![0, 2]));
        assert_eq!(
            picker.asked.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the picker is consulted exactly once per grid"
        );

        // A picker that declines turns the grid back into a plain fallback, not a false success.
        let declining =
            SquireHost::with_endpoint("http://host:8477/sse").with_picker(Arc::new(FixedPicker {
                answer: None,
                asked: std::sync::atomic::AtomicUsize::new(0),
            }));
        assert_eq!(declining.picker.as_ref().unwrap().pick(&grid), None);
    }
}
