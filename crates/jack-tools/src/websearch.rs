//! The `WebSearch` tool — a real browser on the Squire host (#555).
//!
//! The model-facing surface (name `WebSearch`, `input_schema`, description scaffold, numbered
//! result list) is the captured one and is **preserved** (`docs/spec/tools/websearch.md` §2). What
//! changes is what answers the query: **Google, through a headed browser on the fleet host**, instead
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

// Unconditional: [`create_session_args`] is `pub` and takes a `Path`, so it must build in a
// default build too — the CLI calls it from one.
use std::path::Path;
#[cfg(any(feature = "webfetch", test))]
use std::path::PathBuf;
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
        Self::with_env(&DescriptionEnv::from_process(&cwd, true))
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
    ///
    /// **Google gets `udm=14` (web-only results), and it is not cosmetic.** Without it Google
    /// answers on its AI/"results from the web" surface, which does **not** apply `site:` — a
    /// pinned query came back entirely off-site while the search box still showed the operator, so
    /// the query was not rewritten, only the widget that answered it. Measured on real Chrome
    /// 157 (not Chrome for Testing) with the same query and profile: `site:docs.kernel.org cgroup`
    /// → 0/9 results on the pinned host without `udm=14`, **10/10** with it; `site:docs.kernel.org
    /// memory.max` → 0/9 without, **10/10** with. That is why [`honours_operators`] can credit
    /// Google: the operator works on the surface this URL actually reaches.
    #[must_use]
    pub fn query_url(self, query: &str) -> String {
        let encoded = percent_encode(query);
        match self {
            Engine::Google => {
                format!("https://www.google.com/search?q={encoded}&udm=14")
            }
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

/// Why an attempt was abandoned (§4.2's optional `reason` field).
///
/// Adds the one abandonment §4.3 could not previously express: a page that **loaded normally** and
/// returned results which did not satisfy the query's own operators. §4.3 legalises a fallback
/// behind `solve=attempted` or `challenge=hard-block`, and neither describes this — the page was
/// fine, the *results* were wrong. Without a third reason the operator escalation would have to
/// either misreport `fallback` or fail the invariant, and the invariant passing vacuously is the
/// quiet weakening `docs/provenance/tools/555-websearch-solver-gap.md` forbids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The attempt was not abandoned for a reason this field records.
    None,
    /// The engine returned results, but none satisfied the query's own `site:`/`-site:`/
    /// `filetype:` operators — the engine ignored them.
    OperatorViolation,
}

impl Reason {
    /// The fixed spelling the record uses.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::None => "none",
            Reason::OperatorViolation => "operator-violation",
        }
    }
}

/// One record line: one engine attempt, and the facts §4.2 requires of it.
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
    /// Why this attempt was abandoned, when it was (§4.2's optional field).
    pub reason: Reason,
}

impl Attempt {
    /// The record line: the named prefix, then space-separated `key=value` in §4.2's order.
    ///
    /// `reason=` is emitted **only when it has a value**, so an ordinary attempt's line stays
    /// byte-identical to the one §4.4 asserts on. A field appended to every line would change the
    /// shape the spec pins; a field that appears when it applies does not.
    #[must_use]
    pub fn line(&self) -> String {
        let base = format!(
            "{RECORD_PREFIX}engine={} challenge={} solve={} fallback={}",
            self.engine.as_str(),
            self.challenge.as_str(),
            self.solve.as_str(),
            if self.fallback { "yes" } else { "no" }
        );
        match self.reason {
            Reason::None => base,
            other => format!("{base} reason={}", other.as_str()),
        }
    }
}

/// §4.3's invariant, as a pure function of the record list.
///
/// > An attempt with `fallback=yes` is legal **only if** some earlier attempt in the same call
/// > carries `solve=attempted` (whatever its outcome), `challenge=hard-block`, or
/// > `reason=operator-violation`.
///
/// The third clause is the #555 operator ruling of 2026-11-13 and it is deliberately narrow: it
/// admits exactly one abandonment that is neither a solve attempt nor a block, and only where the
/// record names it. Without it, escalating off Google because Google ignored `site:` would produce a
/// `fallback=yes` with nothing legalising it — and the two dishonest alternatives were to report
/// `fallback=no` (false by §4.2's own definition of the field) or to stop escalating (not what was
/// decided).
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
                prior.solve == Solve::Attempted
                    || prior.challenge == Challenge::HardBlock
                    || prior.reason == Reason::OperatorViolation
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
    /// The browser that launched is one sites treat as automation (Chrome for Testing), so the
    /// search was refused rather than measured on it.
    ///
    /// Its own variant, not [`Answer::Headless`] (it is not headless) and not
    /// [`Answer::Unreachable`] (it reached the server — the *binary* is wrong). Like
    /// [`Answer::Headless`] it is a refusal about **Jack's own browser**, so it fails verbatim and
    /// is never retried on another engine: every engine would be searched with the same wrong
    /// browser, and a wrong browser produces wrong results rather than an error.
    UntrustworthyBinary {
        /// The `Browser:` line Squire reported, plus what to do about it.
        detail: String,
    },
}

/// Whether the browser a session is created for starts `--headless` or as a visible window.
///
/// **Headless is the default (#834).** A visible browser is the fallback, opened only after the
/// headless browser's own check actually refused — the page's self-report or a probe failure, never
/// a launch failure and never speculatively. Passed into [`create_session_args`] rather than
/// assumed, so the choice is made by [`after_headless_check`] and nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
    /// No window anywhere: `--headless`. The default on every launch.
    Headless,
    /// A real window on the private display (Xvfb on Linux, off-screen elsewhere). The fallback.
    Visible,
}

impl Visibility {
    /// `true` for [`Visibility::Headless`], so the JSON field is `headless: true` on the default.
    #[must_use]
    pub fn headless(self) -> bool {
        matches!(self, Self::Headless)
    }
}

/// The `create_session` argument builder, shared by **both** producers (#834).
///
/// There used to be two of these: this crate's `SquireHost::create_session_args` and a hand-built
/// `{"platform":"web"}` in the CLI's implicit-session path. The CLI's copy sent no `headless` at
/// all and so quietly tracked Squire's own default — the exact silent coupling that let #555's
/// ruling rot. One builder now serves both, and it always names `headless` explicitly.
///
/// `platform` is `"web"` and is the field the tool actually declares and requires
/// (`create-session.js:545`). The older `sessionType` is not in the schema, so Squire ignored it
/// and the call came back empty on the live host.
#[must_use]
pub fn create_session_args(
    url: Option<&str>,
    profile: Option<&Path>,
    attach: Option<&str>,
    visibility: Visibility,
) -> serde_json::Value {
    session_args_with(
        chrome_override().as_deref(),
        url,
        profile,
        attach,
        visibility,
    )
}

/// [`create_session_args`] with the pinned browser binary injected, so a test need not touch the
/// process environment (`std::env::set_var` races every sibling test in the binary).
#[must_use]
fn session_args_with(
    chrome: Option<&str>,
    url: Option<&str>,
    profile: Option<&Path>,
    attach: Option<&str>,
    visibility: Visibility,
) -> serde_json::Value {
    // `headless` is always sent, never omitted: Squire defaults it true by `opts.headless !== false`
    // (`create-session.js:189`), so an omitted field would silently follow Squire's future behaviour
    // instead of stating what #834 asked for.
    let mut args = json!({ "platform": "web", "headless": visibility.headless() });
    if let Some(chrome) = chrome {
        args["executablePath"] = Value::String(chrome.to_owned());
    }
    if let Some(url) = url {
        args["url"] = Value::String(url.to_owned());
    }
    // Attach first, profile only when not attaching. A `userDataDir` alongside a `cdpEndpoint`
    // describes a launch that is not happening, and Squire ignores it there anyway.
    if let Some(attach) = attach {
        args["cdpEndpoint"] = Value::String(attach.to_owned());
    } else if let Some(profile) = profile {
        args["userDataDir"] = Value::String(profile.to_string_lossy().into_owned());
    }
    args
}

/// What to do after the headless check has been asked about a session.
///
/// Pure, and taking the check's own refusal rather than a browser, so a unit test drives the
/// decision with no host and no live server. The trigger is the existing verification refusal
/// ([`SquireHost::check_headless`]) and not a guess: only a real `Some(refusal)` escalates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterCheck {
    /// The check passed, or this was already the visible retry: carry on as we are.
    Stay,
    /// The headless browser failed the check: reopen visible and re-check.
    GoVisible,
}

/// Decide whether a headless check that REFUSED earns the one visible retry (#834).
///
/// **Visible only after a real refusal, and only once.** The refusal is [`check_headless`]'s own —
/// the page's self-report or a probe fault — and not a launch failure. `already_visible` is the
/// anti-loop guard: on the visible retry a second refusal must end as the error rather than open
/// another browser.
#[must_use]
pub fn after_headless_check(refusal: Option<&str>, already_visible: bool) -> AfterCheck {
    match (refusal, already_visible) {
        (Some(_), false) => AfterCheck::GoVisible,
        _ => AfterCheck::Stay,
    }
}

/// The one sentence told to the operator when the fallback fires (#834).
///
/// Emitted exactly once per search — not once per engine and not once per attempt — because it is
/// about the browser the whole search will share.
#[must_use]
pub fn fallback_notice() -> &'static str {
    "The headless browser failed its check, so a visible browser is being opened instead."
}

/// One search attempt, escalated to a visible browser if — and only if — the headless one failed
/// the check (#834).
///
/// Generic over the host and free-standing so a test can drive the whole decision and the one
/// retry with a scripted stand-in, no browser and no live server. It exists precisely so the loop
/// rules ("once", "a second failure ends as an error") are pinned by a unit test rather than only
/// by a live run.
///
/// The order is: search; on [`Answer::Headless`] ask [`after_headless_check`]; if that says
/// [`AfterCheck::GoVisible`], raise the visibility, tell the operator once, and search **exactly
/// once** more. The second result is returned whatever it is — a second refusal included, which is
/// what stops a loop.
pub async fn search_with_visibility_fallback<H: BrowserHost + ?Sized>(
    host: &H,
    engine: Engine,
    query: &str,
) -> Answer {
    match host.search(engine, query).await {
        Answer::Headless { detail } => {
            if after_headless_check(Some(&detail), host.visible()) == AfterCheck::GoVisible {
                host.go_visible().await;
                host.set_notice(fallback_notice().to_string());
                return host.search(engine, query).await;
            }
            Answer::Headless { detail }
        }
        other => other,
    }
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

    /// Whether this host has already opened a visible browser for #834's fallback.
    ///
    /// The anti-loop guard for [`after_headless_check`]: a host that is already visible must not be
    /// asked to go visible again. Defaults to `false`, so a host that never falls back is unchanged.
    fn visible(&self) -> bool {
        false
    }

    /// Reopen the browser **visible** after the headless browser failed its check (#834).
    ///
    /// Owner of the browser and session here, so this tears both down: the next `search` creates a
    /// fresh session on a visible browser. Idempotent (a second call is a no-op). Defaults to
    /// nothing, because a host with no browser of its own has nothing to reopen.
    async fn go_visible(&self) {}

    /// Take the one-shot #834 notice, if the fallback has fired since this was last read.
    ///
    /// **Taken, not read**, so the operator is told exactly once: a notice left in place would be
    /// repeated on every later result from the same host, and one re-read per engine would repeat it
    /// within a single search. Defaults to `None` for a host with no fallback.
    fn take_notice(&self) -> Option<String> {
        None
    }

    /// Arm the one-shot #834 notice for the next rendered result.
    ///
    /// Separate from [`BrowserHost::go_visible`] so the loop can drive both through the seam and a
    /// test can observe the notice without a real browser. Defaults to nothing.
    fn set_notice(&self, _notice: String) {}

    /// Arm this call's start watch: where a slow first launch may be announced, and what can stop
    /// it (#1053). Defaults to nothing, so a host that never launches a browser is unchanged.
    fn watch_start(&self, _watch: crate::start_watch::StartWatch) {}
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

/// The `q=` value of an already-decoded query string, if it carries one.
///
/// Both sides of the stale-page comparison are engine search URLs, so the parameter is read
/// structurally rather than by a substring test: `&q=rust` must not match a query called `rusty`.
#[cfg(any(feature = "webfetch", test))]
fn query_param(text: &str) -> Option<String> {
    text.split(['?', '&', '#'])
        .skip(1)
        .find_map(|pair| pair.strip_prefix("q="))
        .map(|value| value.replace('+', " "))
}

/// The identity of a page for the stale-page guard: host plus the `q=` the query asked for.
///
/// Engines rewrite the URL around the query — Google bounces through a consent host, adds `udm=14`,
/// and re-encodes hoping to look like a typed one — so comparing the whole thing mismatches on a
/// correct load. **Host and the query are the parts the query itself decides**, and the ones that
/// change when the page is stale: a previous query's page keeps the old host with the OLD `q=`,
/// which is exactly the wrong-page symptom. `None` means the URL names no `q=` at all, which for a
/// search URL is itself a mismatch.
#[cfg(any(feature = "webfetch", test))]
fn page_identity(url: &str) -> Option<(String, String)> {
    let host = crate::webfetch::host_of(url)?;
    let query = query_param(url)?;
    let query = percent_decode(&query);
    (!query.trim().is_empty()).then_some((host, query.trim().to_string()))
}

/// Whether the page now in front is the one `wanted` asked for.
///
/// Compares [`page_identity`]'s host and `q=` only; the scheme, the trailing parameters
/// (`udm=14`) and the path are ignored, because an engine legitimately rewrites all three while
/// still answering the right question. Percent-decoded on both sides, because the page's own
/// `location.href` and the URL Jack built encode differently and that is not a mismatch.
///
/// **A page with no `q=` of its own is accepted when it is still on the engine's host.** Google
/// answers a captcha with `/sorry/index?continue=…`, which names no `q=`; refusing it would report
/// an ordinary captcha as "the page would not arrive" and skip §4's solver, inverting the ordering
/// the record exists to prove. The page's own host is the evidence still left, and reading the
/// page's text is what `classify_page` does next. A cross-host bounce (the consent wall) and a
/// blank page carry no such evidence and stay a mismatch.
#[cfg(any(feature = "webfetch", test))]
#[must_use]
fn is_the_requested_page(wanted: &str, actual: &str) -> bool {
    let Some(wanted) = page_identity(wanted) else {
        return false;
    };
    match page_identity(actual) {
        Some(actual) => wanted == actual,
        None => crate::webfetch::host_of(actual) == Some(wanted.0),
    }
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

/// What the filters left, and what they had to go through.
///
/// A struct rather than a tuple because the operator stage's count has to reach the model-facing
/// text: a silently dropped result would let the model believe the engine obeyed an operator it
/// ignored, which is the defect this stage exists to fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filtered {
    /// The hits that survived every filter, capped at [`MAX_RESULTS`].
    pub shown: Vec<Hit>,
    /// How many survived every filter **before** the cap — what makes §6.1's marker true of the
    /// thing that was cut: "showing 8 of 23" requires knowing there were 23, and a marker that
    /// cannot know its total must not invent one (§6.2).
    pub total: usize,
    /// How many the operator stage alone dropped, for the sentence the model reads.
    pub operator_dropped: usize,
    /// How many results the engine returned, before the operator stage — the denominator of that
    /// sentence, so "3 of 8" cannot be misread as "3 of everything".
    pub total_before_operators: usize,
}

/// Apply the domain filters, then the query's own operator constraints, then the cap.
///
/// **Two filter stages, and they are not the same thing.** The domain stage enforces the caller's
/// structured `allowed_domains`/`blocked_domains`; the operator stage enforces what the *model*
/// wrote into `query` with `site:`/`-site:`. Keeping them separate is what lets the second one
/// report its own count: a structured field the caller set is not a surprise to be explained, a
/// model-written operator the engine ignored is.
fn filter_hits(
    hits: Vec<Hit>,
    allowed: &[String],
    blocked: &[String],
    constraints: &Constraints,
) -> Filtered {
    let kept: Vec<Hit> = hits
        .into_iter()
        .filter(|hit| allowed.is_empty() || allowed.iter().any(|d| host_matches(&hit.url, d)))
        .filter(|hit| !blocked.iter().any(|d| host_matches(&hit.url, d)))
        .collect();
    let total_before_operators = kept.len();
    let mut kept = kept;
    let mut operator_dropped = 0usize;
    if !constraints.is_empty() {
        let before = kept.len();
        kept.retain(|hit| constraints.satisfied_by(&hit.url));
        operator_dropped = before - kept.len();
    }
    let total = kept.len();
    Filtered {
        shown: kept.into_iter().take(MAX_RESULTS).collect(),
        total,
        operator_dropped,
        total_before_operators,
    }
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

/// Whether `engine` honours `site:` on a **results page** in an automated session.
///
/// Measured, not assumed, and the Google row below corrects an earlier wrong reading. The first
/// measurement (2026-11-13) submitted Google **without `udm=14`** and saw nothing on the pinned
/// host, and that was written down as "Google ignores `site:` in automation". It does not. The
/// surface reached by the bare URL — Google's AI/"results from the web" answer — does not apply the
/// operator, while the search box still echoes it verbatim, so the query looked honoured and was
/// not. On that surface the organic list is simply absent, and `#rso` returns other blocks:
///
/// | Google, real Chrome 157, same query + profile | `#rso` on pinned host | verdict |
/// |---|---|---|
/// | `site:docs.kernel.org cgroup`, bare URL | **0/9** (hacktricks, lwn, manning) | operator ignored |
/// | `site:docs.kernel.org cgroup`, `&udm=14` | **10/10** | honoured |
/// | `site:docs.kernel.org memory.max`, bare URL | **0/9** (strategyquant, tiktok, amazon.de) | operator ignored |
/// | `site:docs.kernel.org memory.max`, `&udm=14` | **10/10** | honoured |
///
/// Same browser, same profile, same query: the only variable is `udm=14`, so the defect was the URL
/// we built, not Google. [`Engine::query_url`] now sends it, which is what lets Google be credited
/// here rather than treated as incapable and routed around.
///
/// | engine | `site:github.com rust async` | verdict |
/// |---|---|---|
/// | Google (with `udm=14`) | organic list, operator applied | **honoured** |
/// | Bing | "One last step / Please solve the challenge" | **unmeasurable** — a bot challenge |
/// | Brave | 28/40 result links on github.com vs **0/40** on the bare query | **honoured** |
/// | DuckDuckGo | every external link `github.com`/`gist.github.com`, flips the same way | **honoured** |
///
/// Brave's `0/40` on the bare query is what makes this a restriction rather than a coincidence of
/// ranking, and Brave prints its own "Only showing results from …" chip. The escalation order stays
/// the §3 set **filtered down to the engines that can actually honour the operator**, keeping §3's
/// relative order, and Google is no longer excluded from it.
///
/// Bing is deliberately absent rather than merely untested: it served a challenge instead of a
/// results page, so it has no measured answer to give. An engine is not credited on the grounds
/// that its failure was uninformative.
fn honours_operators(engine: Engine) -> bool {
    matches!(engine, Engine::Google | Engine::Brave | Engine::DuckDuckGo)
}

/// The constraints a query states about its **results**, which are a fact about each URL.
///
/// Read out of the model's operators without ever writing to them: this is a read-only derivation,
/// which is what makes it different from editing the query. The model's text is passed through
/// intact; this struct only lets the tool *check* what came back against what was asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Constraints {
    /// Hosts every result must be on (`site:x`), lower-cased and wildcard-stripped.
    pub sites: Vec<String>,
    /// Hosts no result may be on (`-site:x`).
    pub excluded_sites: Vec<String>,
}

impl Constraints {
    /// Whether any constraint was stated at all.
    ///
    /// An unconstrained query has **no** verdict about its results, which is why this is asked
    /// before [`Self::satisfied_by`] is used: reporting "satisfied" for a query that pins nothing
    /// would turn a cross-check into a free pass.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sites.is_empty() && self.excluded_sites.is_empty()
    }

    /// Derive the constraints from a query's operator text.
    ///
    /// `site:` and `-site:` only. `filetype:` and the date bounds are **not** derived here even
    /// though they are the same kind of fact: their rows carry no domain pin, so this branch has no
    /// measured verdict for them, and inventing a parser for an unmeasured operator is how an
    /// untested rule ships. `site:` is the one the domain filter depends on and the one that was
    /// measured.
    #[must_use]
    pub fn from_query(query: &str) -> Self {
        let mut constraints = Constraints::default();
        for term in query.split_whitespace() {
            let (negated, bare) = match term.strip_prefix('-') {
                Some(rest) => (true, rest),
                None => (false, term),
            };
            // A grouped spelling `(site:a OR site:b)` reaches here as `(site:a` — the bracket is
            // part of the term, not of the domain. Stripping it is what stops the first arm of a
            // model-written OR group being silently missed.
            let bare = bare.trim_start_matches(['(', '[', '{']);
            let Some(value) = bare.strip_prefix("site:") else {
                continue;
            };
            // A `site:` value stops at a quote, bracket or pipe: the operator ends with its token,
            // and `site:("a" OR "b")` is not a domain pin this branch can check mechanically.
            let value = value
                .trim_matches(|c: char| {
                    matches!(c, '"' | '\'' | '(' | ')' | '|' | '[' | ']' | '{' | '}')
                })
                .trim_end_matches(',');
            let domain = normalise_domain(value);
            if domain.is_empty() {
                continue;
            }
            if negated {
                constraints.excluded_sites.push(domain);
            } else {
                constraints.sites.push(domain);
            }
        }
        constraints
    }

    /// Fold the structured domain fields in, so a constraint reaches the filter even where the
    /// engine's syntax could not carry it.
    ///
    /// This is the "whether from `allowed_domains`/`blocked_domains` or written by the model" half
    /// of the operator ruling: on DuckDuckGo a multi-domain allow-list emits **no** operator, so a
    /// derivation that read only the sent text would silently claim the query pinned nothing.
    #[must_use]
    pub fn with_domains(mut self, allowed: &[String], blocked: &[String]) -> Self {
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
        // Only add a domain that is not already present, so the model writing `site:x` and the
        // caller also passing `allowed_domains: ["x"]` do not double-count in the record.
        for domain in allowed {
            if !self.sites.contains(&domain) {
                self.sites.push(domain);
            }
        }
        for domain in blocked {
            if !self.excluded_sites.contains(&domain) {
                self.excluded_sites.push(domain);
            }
        }
        self
    }

    /// Whether `url` satisfies every constraint the query stated.
    ///
    /// Every result must be on an allowed site (when any was pinned) and on no excluded one.
    /// `-site:` alone is a real constraint: it was the row that returned `scribd.com` and
    /// `slideshare.net` while asking to exclude medium and reddit.
    #[must_use]
    pub fn satisfied_by(&self, url: &str) -> bool {
        let Some(host) = crate::webfetch::host_of(url) else {
            return false;
        };
        if !self.sites.is_empty()
            && !self
                .sites
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        {
            return false;
        }
        !self
            .excluded_sites
            .iter()
            .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
    }

    /// How many of `hits` satisfy the constraints — and, separately, how many there were.
    ///
    /// Two numbers because both are load-bearing: zero of zero is "nothing came back", and zero of
    /// eight is "the engine ignored the operator". Collapsing them would report an empty page as an
    /// operator violation.
    #[must_use]
    pub fn count_satisfied(&self, hits: &[Hit]) -> (usize, usize) {
        (
            hits.iter()
                .filter(|hit| self.satisfied_by(&hit.url))
                .count(),
            hits.len(),
        )
    }

    /// The constraints as a person would read them back, for the sentence that says what was
    /// enforced. `None`-safe: an empty constraint set describes itself as `none`.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.sites.is_empty() {
            parts.push(format!("site:{}", self.sites.join(" | site:")));
        }
        for domain in &self.excluded_sites {
            parts.push(format!("-site:{domain}"));
        }
        if parts.is_empty() {
            "none".to_string()
        } else {
            parts.join(" ")
        }
    }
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

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        // #1053: the start watch is armed HERE, from the call's own context — the live output sink
        // is the line channel and `ctx.cancelled` is the turn's stop. Both belong to this call, so
        // a start that arrives at a warm browser is still the one this context armed.
        self.host.watch_start(crate::start_watch::StartWatch {
            notice: ctx.output.clone(),
            cancelled: ctx.cancelled.clone(),
            bound: crate::start_watch::start_bound(),
        });
        let mut out = self.call_with_fallback(input).await;
        // #834: the fallback fires inside the host, but the operator hears about it here, once,
        // prepended to whatever the call produced. Taken rather than read, so a search that spent
        // several engines is still told once and a later search is not told again.
        //
        // Attached to the FAILURE as well as the success, because a visible retry that also fails
        // is the one case where the sentence matters most: without it the operator reads a bare
        // refusal about a browser they were never told had been swapped, and has no way to know a
        // fallback happened at all. `harness_authored` is left exactly as the producer set it —
        // the note is Jack's own text and the refusal is already Jack-authored.
        if let Some(note) = self.host.take_notice() {
            match &mut out {
                Outcome::Ok { content, .. } => {
                    *content = if content.is_empty() {
                        note
                    } else {
                        format!("{note}\n\n{content}")
                    };
                }
                Outcome::Error { message, .. } => {
                    *message = format!("{note}\n\n{message}");
                }
                _ => {}
            }
        }
        out
    }
}

impl WebSearch {
    /// The search itself, before the #834 notice is attached.
    ///
    /// An inherent method rather than part of `Tool`: `call` has to run this first and then
    /// prepend the notice to whatever it produced, and a trait method could not be given that
    /// wrapper without duplicating the body.
    async fn call_with_fallback(&self, input: Value) -> Outcome {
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
        //
        // The constraints are derived READ-ONLY from the operators — the model's query is never
        // edited, and the structured fields are folded in so a restriction the engine's syntax
        // could not carry (DuckDuckGo's single `OR`) still reaches the filter.
        let constraints = Constraints::from_query(query).with_domains(&allowed, &blocked);

        let mut record: Vec<Attempt> = Vec::new();
        // Why an earlier engine was abandoned, for the sentence the model reads (§4.4).
        let mut abandoned: Option<(Engine, String)> = None;
        // Set once an engine's results were rejected for ignoring the query's operators, so the
        // remaining engines that do not honour operators are skipped rather than asked the same
        // question with the same answer. Google-first stays true: this only ever skips a *later*
        // engine, and only after Google has actually been read.
        let mut escalated_on_operators = false;

        let mut chosen: Option<(Engine, Vec<Hit>)> = None;

        for (index, engine) in WebSearch::engines().into_iter().enumerate() {
            let fallback = index > 0;
            if escalated_on_operators && !honours_operators(engine) {
                // Measured above: this engine does not honour `site:`, so asking it the same
                // operator-bearing query would spend a page to learn what is already known.
                continue;
            }
            // Per engine, so a fallback engine receives the operator syntax it can actually honour.
            let sent = operator_query(engine, query, &allowed, &blocked);
            if let Some(wait) = self.pace.charge(engine) {
                Self::log_record(&record);
                return Outcome::error(Pace::refusal(engine, wait));
            }
            // #834: through the shared driver, so the one visible retry belongs to ANY host on the
            // seam rather than only to `SquireHost`, and a test can drive it with a scripted host.
            match search_with_visibility_fallback(self.host.as_ref(), engine, &sent).await {
                Answer::Results(hits) => {
                    // The operator check, and it is a fact about the URLs rather than an opinion
                    // about the page: when the query pinned `site:`/`-site:` and NOT ONE result
                    // satisfies it while some engines in the set are measured to honour it, this
                    // engine ignored the operator. Escalating on that is the operator ruling of
                    // 2026-11-13; the record names the reason, which is what makes the `fallback`
                    // below legal under §4.3 rather than a quiet weakening of it.
                    let violated = !constraints.is_empty()
                        && !hits.is_empty()
                        && constraints.count_satisfied(&hits).0 == 0;
                    let escalation_available = WebSearch::engines()
                        .into_iter()
                        .skip(index + 1)
                        .any(honours_operators);
                    if violated && escalation_available {
                        record.push(Attempt {
                            engine,
                            challenge: Challenge::None,
                            solve: Solve::NotNeeded,
                            fallback,
                            reason: Reason::OperatorViolation,
                        });
                        escalated_on_operators = true;
                        abandoned.get_or_insert_with(|| {
                            (
                                engine,
                                format!(
                                    "returned {} result(s) and not one satisfied the query's own \
                                     operators, so this engine ignored them",
                                    hits.len()
                                ),
                            )
                        });
                        continue;
                    }
                    record.push(Attempt {
                        engine,
                        challenge: Challenge::None,
                        solve: Solve::NotNeeded,
                        fallback,
                        reason: Reason::None,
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
                        reason: Reason::None,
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
                                        reason: Reason::None,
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
                                reason: Reason::None,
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
                        reason: Reason::None,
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
                    //
                    // #907's third defect is the sentence after the reason: search is DOWN, and the
                    // model must not go and invent a backend. After a bare failure a model said
                    // "using the local SearXNG directly" and tried a `localhost:8484` that nothing
                    // in Jack, the operator config or the project ever named.
                    Self::log_record(&record);
                    return Outcome::error(format!(
                        "WebSearch: search is UNAVAILABLE — its browser server did not answer at \
                         {} ({detail}). With no {SETTING} set, Jack starts and runs that server \
                         itself; set {SETTING} to use a Squire already running somewhere you control.\n\
                         Do not go looking for another search endpoint, and do not guess one: there \
                         is no SearXNG, no other port and no fallback backend here. Either use \
                         WebFetch on a canonical URL you already know, or tell the user search is \
                         down and why.",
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
                Answer::UntrustworthyBinary { detail } => {
                    // #555: also Jack's own browser, and also never retried. A Chrome-for-Testing
                    // launch reached the server perfectly well, so retrying another engine would
                    // spend three more pages measuring the same wrong binary.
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

        let filtered = filter_hits(hits, &allowed, &blocked, &constraints);
        // The §4.4 sentence a failed solve or a block earns. Kept separate from the operator
        // escalation because they are different findings and §4.4 forbids reporting the engine
        // change as though it were the result of the search: on an operator escalation the result
        // list is real and is shown, with the reason stated beside it rather than instead of it.
        let fell_back = abandoned.as_ref().map(|(from, why)| {
            format!(
                "Fell back to {} — {} {}.",
                engine.as_str(),
                from.as_str(),
                why
            )
        });
        // The operator post-filter's own sentence. A read-only filter is not an edit to the
        // model's query — the model wrote the operator, this honours it — but a silently dropped
        // result would let the model believe the engine obeyed, so the count is stated.
        let operator_sentence = (filtered.operator_dropped > 0 && !filtered.shown.is_empty()).then(|| {
            format!(
                "{} of {} result(s) did not satisfy the query's own operator(s) {} and were dropped.",
                filtered.operator_dropped,
                filtered.total_before_operators,
                constraints.describe()
            )
        });
        let content = if filtered.shown.is_empty() && filtered.operator_dropped > 0 {
            // The engine DID return results and the query's own operators rejected every one.
            // Reporting "No results for …" here would state an empty web for a page that was not
            // empty — §6.1's failure mode, and §6.2 forbids inventing a total to justify it.
            let mut out = format!(
                "0 usable result(s) for `{query}` on {}: it returned {} result(s) and none \
                 satisfied the query's own operator(s) {}.",
                engine.as_str(),
                filtered.total_before_operators,
                constraints.describe()
            );
            if let Some(sentence) = fell_back.as_deref() {
                out.push(' ');
                out.push_str(sentence);
            }
            out
        } else {
            render(
                query,
                &filtered.shown,
                filtered.total,
                &allowed,
                &blocked,
                fell_back.as_deref(),
            )
        };
        let content = match operator_sentence {
            Some(sentence) => format!("{sentence}\n\n{content}"),
            None => content,
        };
        let data = json!({
            "query": query,
            // The string the ANSWERING engine was given, so an operator the render never shows is
            // still visible to a caller debugging why results were narrow.
            "sent_query": operator_query(engine, query, &allowed, &blocked),
            "engine": engine.as_str(),
            "fallback": abandoned.is_some(),
            "count": filtered.shown.len(),
            "total": filtered.total,
            // The operator stage's own numbers, so a caller can tell "the engine returned little"
            // from "the engine returned plenty and the operator dropped it".
            "operator": constraints.describe(),
            "operator_dropped": filtered.operator_dropped,
            "results": filtered.shown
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
    /// The **MCP** handshake state (#907), not a browser session.
    ///
    /// Squire never accepted session-less calls: a `tools/call` without an `Mcp-Session-Id` answers
    /// `400 No valid session ID provided`. Kept from `initialize` and sent on every later request,
    /// and dropped again when the server disowns it so the next call re-initializes.
    #[cfg(feature = "webfetch")]
    mcp: tokio::sync::Mutex<McpHandshake>,
    /// Set once the page has confirmed it sees no headless tells (#555), so the probe runs once per
    /// host rather than on every engine. A refusal is deliberately not cached: it returns early.
    #[cfg(feature = "webfetch")]
    headless_checked: std::sync::OnceLock<bool>,
    /// Whether this host has already taken the visible fallback (#834).
    ///
    /// The anti-loop guard for [`after_headless_check`]: once true, a second refusal is reported as
    /// the error rather than spent on another browser.
    #[cfg(feature = "webfetch")]
    visible: std::sync::atomic::AtomicBool,
    /// Set once a failed owning launch has been announced and the server asked to launch instead.
    ///
    /// The launch is retried on every search, so without this the same failure would be logged once
    /// per search; the flag makes the note one per host, the "announce once" purpose [`visible`] and
    /// [`headless_checked`] already serve. Set on the first failure and never cleared: a browser
    /// that came back is visible through the session reply's binary line anyway.
    #[cfg(feature = "webfetch")]
    launch_fell_back: std::sync::OnceLock<()>,
    /// The one-shot #834 notice, **taken** rather than read so it can be rendered exactly once.
    #[cfg(feature = "webfetch")]
    notice: Mutex<Option<String>>,
    /// This call's start watch (#1053): the line channel, the cancel signal and the bound.
    ///
    /// Replaced at every call rather than set once: both closures belong to the CALL, and a stale
    /// one from a finished turn would tell a screen that is gone.
    #[cfg(feature = "webfetch")]
    watch: Mutex<crate::start_watch::StartWatch>,
    /// The one browser this host attaches to (#777), or `None` until the first search.
    ///
    /// Held for the life of the host for the reason `bundled` is: it is the durable object under a
    /// stateless server. A session cannot be, because a stateless Squire's session map is
    /// per-request — so every call must attach to something that outlives it, and the browser is
    /// that something. Jack launches it once on the private display and kills it on idle or on
    /// drop; a browser Jack did not launch is attached and left alone.
    #[cfg(feature = "webfetch")]
    browser: Arc<Mutex<Option<Arc<Mutex<crate::websearch_browser::Browser>>>>>,
    /// The endpoint actually dialled, once one has been resolved.
    ///
    /// Needed because with no [`SETTING`] the bundled browser picks a free port at start, so the
    /// configured value (`None`) is not an address. A failure message that printed the default
    /// constant instead would name a port nothing is listening on — see [`SquireHost::endpoint`].
    #[cfg(feature = "webfetch")]
    resolved: std::sync::OnceLock<String>,
    /// A profile pinned by the caller instead of derived from the environment.
    ///
    /// Only the test seam ([`SquireHost::with_endpoint`]) sets it. Tests cannot use the environment
    /// the way production does: [`crate::debug_sink::test_config_dir`] points `JACK_CONFIG_DIR` at
    /// one shared scratch dir for the whole crate and deliberately never restores it, so every test
    /// that took the (now owned) loopback path derived the **same** profile — the losers of its
    /// `flock` then sat out the convergence budget and failed with "another Jack holds the browser
    /// profile … but never opened" (#833).
    #[cfg(feature = "webfetch")]
    profile_override: Option<PathBuf>,
    /// The scratch directory `profile_override` points into, kept so it outlives the host.
    ///
    /// Kept for its `Drop` and never read — dropping it would delete the profile the override
    /// points at — hence the leading underscore.
    #[cfg(all(test, feature = "webfetch"))]
    _test_profile: Option<crate::scratch::ScratchDir>,
}

/// The Squire tool that creates the browser session.
///
/// **Confirmed by the live host run, not by this crate**: the roster is `crates/jack-cli/builtin/
/// squire-tools.json`, and §11.3 records that the `playwright_*` family has no
/// `playwright_get_page_source`, so extraction goes through `playwright_evaluate`.
/// The MCP session header (#907): the id `initialize` issues and every later request must carry.
#[cfg(feature = "webfetch")]
const MCP_SESSION_HEADER: &str = "Mcp-Session-Id";

/// The protocol version Jack speaks on the wire.
#[cfg(feature = "webfetch")]
const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// How far the MCP transport has been set up with the server (#907).
#[cfg(feature = "webfetch")]
#[derive(Debug)]
enum McpHandshake {
    /// Nothing has been agreed yet; the next request starts with `initialize`.
    Uninitialized,
    /// The handshake completed. `None` is a **stateless** server: it answered without issuing an
    /// id and accepts session-less calls, so nothing is sent. That case is the operator stopgap
    /// (`FASTMCP_STATELESS=true`), and re-initializing per call there would be pure overhead.
    Ready(Option<String>),
}

/// Whether the server disowned the session and the call should be retried once after a fresh
/// `initialize` (#907).
///
/// A 404 is the specified "session gone" signal. Squire's FastMCP answers a **400** with `No valid
/// session ID provided` instead, so both count, and the text is matched narrowly so an unrelated
/// 400 is not retried into a duplicate initialize.
#[must_use]
#[cfg(feature = "webfetch")]
fn session_was_disowned(status: u16, body: &str) -> bool {
    status == 404 || (status == 400 && body.to_lowercase().contains("session id"))
}

#[cfg(feature = "webfetch")]
const TOOL_CREATE_SESSION: &str = "create_session";

/// Environment variable naming the Chromium-family binary a web session must launch.
///
/// Set it to fail loudly on a host without real Chrome rather than silently measuring Chrome for
/// Testing; leave it unset and WebSearch still needs no setup. See
/// [`SquireHost::create_session_args`].
const CHROME_ENV: &str = "JACK_CHROME";

/// The Chrome binary the operator pinned via [`CHROME_ENV`], if any.
pub(crate) fn chrome_override() -> Option<String> {
    chrome_override_from(std::env::var(CHROME_ENV).ok())
}

/// [`chrome_override`] with the raw value injected, so the blank-handling rule is testable without
/// mutating the process environment.
///
/// Trimmed and treated as absent when blank, so an empty export (a common way to "unset" in a
/// shell script) does not become the path "" and turn every session into a launch failure.
#[must_use]
fn chrome_override_from(raw: Option<String>) -> Option<String> {
    raw.map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The name of the persistent browser profile directory under Jack's config home.
///
/// `browser-profile` follows the shape the tree already uses for Jack's own state under the config
/// home — `<config home>/debug` for the sink, `<config home>/sage` for the SAGE node,
/// `<config home>/tool-output` for spill (#504, `sage_node.rs:1201`) — so the profile reads as one
/// more piece of Jack's own state rather than a Playwright artifact. It is **not** a browser's own
/// profile name (`Default`, `Profile 1`): those belong to the operator's Chrome.
#[cfg(any(feature = "webfetch", test))]
const BROWSER_PROFILE_DIR: &str = "browser-profile";

/// The persistent browser profile `create_session` points Squire at, given the raw env inputs.
///
/// Resolved through [`jack_config::resolve_config_home`] — the ONE config-home resolver — and never
/// through a second copy of the `$JACK_CONFIG_DIR`-else-`$HOME/.jack` chain: a profile path derived
/// separately could name a directory no other part of Jack treats as its home, which is how a
/// "persistent" profile ends up somewhere nobody looks.
///
/// **It is deliberately not a browser's own profile.** `~/.config/google-chrome`,
/// `~/.config/chromium`, `~/Library/Application Support/Google/Chrome` and the `$XDG_CONFIG_HOME`
/// equivalents belong to the operator, and pointing Squire at one would mix Jack's cookies and
/// history into their real browsing — a privacy failure, not a tidiness one. Jack's home is
/// `~/.jack`, so the profile is `~/.jack/browser-profile`.
///
/// `None` when nothing resolves: with neither `$JACK_CONFIG_DIR` nor `$HOME` there is no Jack home
/// to put a profile in, and **no path is guessed** — the arguments then carry no `userDataDir` and
/// Squire keeps its own default, which is the pre-change behaviour rather than a fabricated path.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
fn browser_profile_dir(config_dir: Option<String>, home: Option<PathBuf>) -> Option<PathBuf> {
    let config_dir = config_dir
        .map(|dir| dir.trim().to_owned())
        .filter(|dir| !dir.is_empty());
    // `resolve_config_home` ignores `home` when the dir is set, so a fully configured launch does
    // not have to have `$HOME` at all (the same rule `config_tool` follows).
    let home = match (config_dir.is_some(), home) {
        (true, home) => home.unwrap_or_default(),
        (false, Some(home)) => home,
        (false, None) => return None,
    };
    Some(jack_config::resolve_config_home(config_dir.as_deref(), &home).join(BROWSER_PROFILE_DIR))
}

/// [`browser_profile_dir`] read from the process environment, through `jack_config` so the keys
/// are the same ones every other consumer reads.
#[cfg(feature = "webfetch")]
fn browser_profile_from_env() -> Option<PathBuf> {
    browser_profile_dir(
        jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

/// Whether the browser is Jack's own to launch and reap, given the configured endpoint.
///
/// **Ownership must not hinge on an endpoint being set (#777 part A).** The code once read
/// "endpoint configured ⇒ someone else's browser", which was written for a *remote* Squire and is
/// false for the live shape: the bundled loopback server's Chrome runs on this very machine. Gating
/// on `endpoint.is_none()` therefore made the server launch the browser, left Jack with no handle to
/// it, and left the process running to collide with the next search on `ProcessSingleton`.
///
/// So the test is the address, not the presence of a string:
///
/// - **no endpoint** — Jack starts the bundled server here, so the browser is certainly Jack's;
/// - **a loopback address** (`127.0.0.0/8`, `::1`, `localhost`) — the server is local, so its
///   browser is Jack's; the server can attach to a local `cdpEndpoint` just as well as Jack can.
///   This is the live shape;
/// - **anything else** — a dotted name, a bare hostname (which may resolve elsewhere by search
///   domain) or a non-loopback IP. Deliberate exception: `cdpEndpoint` is dialled by the server
///   *from its own side*, so a browser Jack launched here on `127.0.0.1` would name the wrong
///   machine on a remote host. There the server keeps its own browser and its own session teardown
///   applies.
///
/// The conservative direction is "not ours": a wrong attach fails the search outright, while a
/// wrong detach only falls back to the pre-existing behaviour of letting the server launch.
///
/// The host is parsed only as far as it takes to answer this — the scheme is stripped and the
/// authority's host taken — so a trailing `/sse`, a port or userinfo cannot change the verdict.
#[must_use]
#[cfg(any(feature = "webfetch", test))]
fn browser_is_jacks(endpoint: Option<&str>) -> bool {
    let Some(endpoint) = endpoint else {
        return true;
    };
    let Some(host) = crate::webfetch::host_of(endpoint) else {
        // An endpoint with no host at all is not dialable, so nothing can be attached remotely;
        // treating it as ours is the safe direction (Jack has a handle and reaps it).
        //
        // Safe for the *kill* question, not obviously safe for the *attach* one (review F3): the
        // `userDataDir` is then sent to a server that may be another machine, naming a local path
        // nothing there writes. A malformed `JACK_SQUIRE_ENDPOINT` therefore reads as local. Kept,
        // because such an endpoint fails the dial anyway and detaching would lose the handle for no
        // error in exchange.
        return true;
    };
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// Navigate the session to a URL.
#[cfg(feature = "webfetch")]
const TOOL_NAVIGATE: &str = "playwright_navigate";
/// Evaluate a JavaScript expression in the page and return its value.
#[cfg(feature = "webfetch")]
const TOOL_EVALUATE: &str = "playwright_evaluate";
/// Squire's captcha solver, offered in the shipped roster since the operator ruling for #555 that
/// the solver must be part of the bundled WebSearch out of the box. Declaring it here is what lets
/// Jack find the solver *before* the server connects. On the floor release (1.34.13) the solver and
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
/// solver ships in **1.34.7**, and the floor this tool requires is **1.34.13** (the release that
/// also registers the captcha tools by default and types a DataDome block); the **v2 checkbox is the
/// live-proven path**. The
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
/// The captcha tools are registered **by default** since 1.34.9, and the floor Jack now requires
/// (1.34.13) inherits that:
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
            mcp: tokio::sync::Mutex::new(McpHandshake::Uninitialized),
            #[cfg(feature = "webfetch")]
            headless_checked: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            visible: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "webfetch")]
            launch_fell_back: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            notice: Mutex::new(None),
            #[cfg(feature = "webfetch")]
            watch: Mutex::new(crate::start_watch::StartWatch::default()),
            #[cfg(feature = "webfetch")]
            browser: Arc::new(Mutex::new(None)),
            #[cfg(feature = "webfetch")]
            resolved: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            profile_override: None,
            #[cfg(all(test, feature = "webfetch"))]
            _test_profile: None,
        }
    }

    /// A host pinned to `endpoint` (the configuration seam).
    ///
    /// Under `webfetch` it also pins its **own** browser profile. The environment cannot serve here:
    /// [`crate::debug_sink::test_config_dir`] points `JACK_CONFIG_DIR` at one shared scratch dir for
    /// the whole crate and deliberately never restores it, so every test host deriving a profile
    /// from it landed on the same directory — and since a loopback endpoint's browser is Jack's own,
    /// the tests collided on its `flock` and the losers failed once the convergence budget ran out
    /// with "another Jack holds the browser profile … but never opened" (#833).
    #[must_use]
    #[cfg(test)]
    pub fn with_endpoint(endpoint: impl Into<String>) -> Self {
        #[cfg(feature = "webfetch")]
        let owned = crate::scratch::ScratchDir::scratch("websearch-profile");
        Self {
            endpoint: Some(endpoint.into().trim_end_matches('/').to_string()),
            #[cfg(feature = "webfetch")]
            bundled: tokio::sync::Mutex::new(None),
            #[cfg(feature = "webfetch")]
            session: Arc::new(Mutex::new(None)),
            #[cfg(feature = "webfetch")]
            mcp: tokio::sync::Mutex::new(McpHandshake::Uninitialized),
            #[cfg(feature = "webfetch")]
            headless_checked: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            visible: std::sync::atomic::AtomicBool::new(false),
            #[cfg(feature = "webfetch")]
            launch_fell_back: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            notice: Mutex::new(None),
            #[cfg(feature = "webfetch")]
            watch: Mutex::new(crate::start_watch::StartWatch::default()),
            #[cfg(feature = "webfetch")]
            browser: Arc::new(Mutex::new(None)),
            #[cfg(feature = "webfetch")]
            resolved: std::sync::OnceLock::new(),
            #[cfg(feature = "webfetch")]
            profile_override: Some(owned.path().to_path_buf()),
            #[cfg(all(test, feature = "webfetch"))]
            _test_profile: Some(owned),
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
        let server = crate::bundled_squire::start(None, &[], &self.watch()).await?;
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

    /// The binary `create_session` says it launched, from its "Browser: …" line.
    ///
    /// Squire 1.34.12 renders `Browser: <engine> — <binary>` (`create-session.js:747`), where the
    /// suffix is `channel chrome` for a pinned channel, the custom path for `executablePath`, or
    /// `bundled Chromium (Chrome for Testing) — fallback`. Older builds print only the engine and
    /// carry no suffix, so this returns `None` there and the caller has nothing to report.
    #[must_use]
    #[cfg(any(feature = "webfetch", test))]
    fn launched_binary(text: &str) -> Option<String> {
        text.lines()
            .find_map(|line| line.trim().strip_prefix("Browser:"))
            .map(|rest| rest.trim().to_owned())
            .filter(|rest| !rest.is_empty())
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

/// The marker Squire uses when it fell back to its own bundled browser.
///
/// `create-session.js:564` warns *"Falling back to bundled Chromium — sites will see Chrome for
/// Testing"*, and the session reply's `Browser:` line then reads
/// `chromium — bundled Chromium (Chrome for Testing) — fallback`.
#[cfg(any(feature = "webfetch", test))]
const CHROME_FOR_TESTING_MARKER: &str = "Chrome for Testing";

/// Whether a `Browser:` line names the bundled Chrome for Testing fallback.
///
/// Matched case-insensitively because the marker reaches us through a prose line, not a field.
#[cfg(any(feature = "webfetch", test))]
#[must_use]
fn is_chrome_for_testing(binary: &str) -> bool {
    binary
        .to_ascii_lowercase()
        .contains(&CHROME_FOR_TESTING_MARKER.to_ascii_lowercase())
}

/// The typed error Squire 1.34.13 throws for a DataDome hard block.
///
/// `create-session.js:737` throws
/// `datadome_hard_block: DataDome refused <url> (<detail>). <why> This is IP/ASN reputation, …`.
/// The prefix is matched rather than the whole sentence because the tail varies by why-branch
/// (patchright retried, retry disabled, attached browser).
#[cfg(any(feature = "webfetch", test))]
const DATADOME_ERROR_PREFIX: &str = "datadome_hard_block:";

/// Classify a `create_session` failure into what the search should do about it.
///
/// **A DataDome hard block is an engine-level block, not a broken browser.** Squire refuses the
/// page on IP/ASN reputation before any challenge exists, so no selector will ever appear and no
/// amount of solving helps — the same reasoning §4.1 uses for a rendered block. Mapping it to
/// [`Answer::Unreachable`] would be a category error with a real cost: it aborts the whole search
/// with "could not reach its browser server", when the browser is fine and a *different engine*
/// may not sit behind the same reputation wall. So it becomes [`Answer::Blocked`], which puts it in
/// §4's ordering and lets the next engine be tried.
///
/// **A Chrome-for-Testing launch is the opposite case**: the server was reached and the browser did
/// launch, so it is neither unreachable nor an engine-specific block. It is Jack's own browser
/// being one that sites treat as automation, which is [`Answer::UntrustworthyBinary`] and is never
/// retried — every engine would be measured on the same wrong binary.
///
/// **Nothing is retried.** The ruling is one engine, one attempt: escalating is an engine change,
/// not a harder second try at the same wall.
#[cfg(any(feature = "webfetch", test))]
#[must_use]
fn session_failure(detail: String) -> Answer {
    if detail.trim_start().starts_with(DATADOME_ERROR_PREFIX) {
        return Answer::Blocked(Block::HardBlock);
    }
    if is_chrome_for_testing(&detail) {
        return Answer::UntrustworthyBinary { detail };
    }
    Answer::Unreachable { detail }
}

/// Where the escalating landing guard ended (#907).
///
/// Kept apart from a plain `Result` because the two ways it can fail mean different things to the
/// model — see [`SquireHost::land_on`].
#[cfg(feature = "webfetch")]
#[derive(Debug)]
enum Landing {
    /// The requested page is in front: its probe, and the session it is in (possibly replaced).
    Landed { probe: String, session: String },
    /// The browser could not be reached at all, so §7's "search is down" text applies.
    Transport(String),
    /// The page was refused as an engine-level block (a DataDome wall on a replacement session).
    Blocked(Answer),
    /// The browser was reached but would not show the requested page.
    Mismatch(String),
}

#[cfg(feature = "webfetch")]
impl SquireHost {
    /// The visibility a session this host creates should use (#834).
    ///
    /// Headless unless the fallback has fired. Read from the same flag [`after_headless_check`]
    /// guards on, so the decision and the launch cannot disagree.
    fn visibility(&self) -> Visibility {
        if self.visible.load(std::sync::atomic::Ordering::Relaxed) {
            Visibility::Visible
        } else {
            Visibility::Headless
        }
    }

    /// Take the one-shot #834 notice, if the fallback has fired since it was last read.
    ///
    /// Taken rather than read so it reaches the model exactly once: a notice left in place would be
    /// repeated on every later result from the same host.
    #[cfg(feature = "webfetch")]
    fn take_notice(&self) -> Option<String> {
        self.notice.lock().unwrap_or_else(|e| e.into_inner()).take()
    }

    /// Arm the one-shot #834 notice, armed by the driver when the fallback fires.
    #[cfg(feature = "webfetch")]
    fn set_notice(&self, notice: String) {
        *self.notice.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice);
    }

    /// This host's start watch (#1053), cloned so the start can hold it across awaits.
    #[cfg(feature = "webfetch")]
    fn watch(&self) -> crate::start_watch::StartWatch {
        self.watch.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Arm this call's start watch (#1053): line channel, cancel signal and bound.
    #[cfg(feature = "webfetch")]
    fn watch_start(&self, watch: crate::start_watch::StartWatch) {
        *self.watch.lock().unwrap_or_else(|e| e.into_inner()) = watch;
    }

    /// Ask the page which headless tells it can see, once per session (#555).
    ///
    /// Returns the refusal text when the browser looks headless, and `None` when it looks like the
    /// headed browser it is supposed to be. **A check that cannot be performed is not a pass**: if
    /// the browser cannot be asked at all, that is reported as a refusal with its own reason,
    /// because "we could not verify we are invisible" and "we are invisible" are different claims
    /// and only the second is safe to search with.
    ///
    /// The refusal is the escalation trigger (#834), and it is the **check's own** refusal: either
    /// the page's self-report (its `navigator.webdriver`, user agent, plugins, languages, headless
    /// default — see [`parse_headless_signals`]) or a probe failure. It is not a launch failure, so
    /// a hostile page that answers the probe dishonestly, or a transient probe fault, escalates
    /// toward the safer browser too.
    #[cfg(feature = "webfetch")]
    async fn check_headless(&self, client: &reqwest::Client, session: &str) -> Option<String> {
        // Only the first page pays: this is a property of the browser, not of the page, so
        // re-asking on every engine would turn a one-off probe fault into a repeated cost.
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
                     Jack runs a headless browser first and retries it visible, and never spoofs \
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
    ///
    /// **The handshake is not optional (#907).** Squire never accepted session-less calls — its
    /// FastMCP default is `stateless: false` — so a bare `tools/call` answers `400 No valid session
    /// ID provided`, which Jack reported as an unreachable browser. This speaks the transport as
    /// specified: `initialize`, then `notifications/initialized`, then every later request carrying
    /// the `Mcp-Session-Id` the server issued. A server that disowns the session (404, or a session
    /// complaint) gets exactly one re-initialize rather than a failed search.
    async fn rpc(
        &self,
        client: &reqwest::Client,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        let endpoint = self.resolve_endpoint().await?;
        let mut reinitialized = false;
        loop {
            let session = self.ensure_session(client, &endpoint).await?;
            let frame = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
            let mut request = client
                .post(&endpoint)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .json(&frame);
            if let Some(session) = &session {
                request = request.header(MCP_SESSION_HEADER, session);
            }
            let response = request.send().await.map_err(|e| e.to_string())?;
            let status = response.status();
            let body = response.text().await.map_err(|e| e.to_string())?;
            if !reinitialized && session_was_disowned(status.as_u16(), &body) {
                reinitialized = true;
                *self.mcp.lock().await = McpHandshake::Uninitialized;
                continue;
            }
            if !status.is_success() {
                return Err(format!("HTTP {} ({})", status.as_u16(), first_line(&body)));
            }
            let value = reply_value(&body)?;
            if let Some(error) = value.get("error") {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error");
                return Err(message.to_string());
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// The MCP session id, running `initialize` first when the transport is not set up.
    ///
    /// Returns `None` for a **stateless** server: the operator stopgap runs Squire with
    /// `FASTMCP_STATELESS=true`, which completes the handshake without issuing an id and accepts
    /// session-less calls, so there is nothing to send — and re-initializing on every call would be
    /// pure overhead. `Ready(None)` records exactly that.
    async fn ensure_session(
        &self,
        client: &reqwest::Client,
        endpoint: &str,
    ) -> Result<Option<String>, String> {
        let mut held = self.mcp.lock().await;
        if let McpHandshake::Ready(session) = &*held {
            return Ok(session.clone());
        }
        let frame = json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {
                "protocolVersion": MCP_PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "jack", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        let response = client
            .post(endpoint)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&frame)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        let issued = response
            .headers()
            .get(MCP_SESSION_HEADER)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let body = response.text().await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!(
                "the browser server refused the MCP handshake: HTTP {} ({})",
                status.as_u16(),
                first_line(&body)
            ));
        }
        // The notification has no id and expects 202; a server that wants it rejects later calls
        // outright, so its own failure is reported rather than skipped.
        if let Some(session) = &issued {
            let notification = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            client
                .post(endpoint)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header(MCP_SESSION_HEADER, session)
                .json(&notification)
                .send()
                .await
                .map_err(|e| e.to_string())?;
        }
        *held = McpHandshake::Ready(issued.clone());
        Ok(issued)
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
    /// **#834 reversed the default: headless is now the default.** Until #834 the browser was always
    /// headed and merely made invisible by a private display; the ruling now is that a **headless**
    /// browser is opened first, and a visible one only after a headless attempt actually failed its
    /// own check ([`Visibility::Visible`], reached only through [`after_headless_check`]). The
    /// Xvfb display and off-screen placement still exist — they are what makes that *fallback*
    /// window invisible — and the fallback is announced to the operator exactly once. `headless` is
    /// always sent either way, never omitted, so it cannot drift back to Squire's own default.
    async fn new_session(
        &self,
        client: &reqwest::Client,
        url: Option<&str>,
    ) -> Result<String, String> {
        let visibility = self.visibility();
        // The persistent profile is **Jack's own, and only when Jack starts the browser itself**.
        // With a remote `JACK_SQUIRE_ENDPOINT` the browser runs on that host, so a `userDataDir`
        // here would name a path nothing writes — and creating it would claim a persistence Jack
        // does not actually have on someone else's machine. A *loopback* endpoint is not remote
        // (#777 part A): its browser runs on this very machine, so this side keeps the profile.
        let ours = browser_is_jacks(self.endpoint.as_deref());
        let profile = match &self.profile_override {
            // A pinned profile wins: it is an exact directory, not one derived from the environment.
            Some(pinned) => Some(pinned.clone()),
            None if ours => browser_profile_from_env(),
            None => None,
        };
        // Created here, where a failure can still be reported to the model, rather than at process
        // start where an unwritable home would be invisible. A profile directory that cannot be
        // made is a **loud** failure: falling back to a throwaway profile would leave a session
        // that silently forgets every cookie, which reads as flaky sites rather than as a fault.
        if let Some(dir) = &profile {
            std::fs::create_dir_all(dir).map_err(|e| {
                format!(
                    "WebSearch: could not create the browser profile {}: {e}. It will not fall \
                     back to a throwaway profile, because a session that silently forgets its \
                     cookies is worse than one that fails loudly.",
                    dir.display()
                )
            })?;
        }
        // **The browser, not the session, is the durable object (#777).** The local Squire is
        // stateless, so no session survives between two searches and each call has to create one.
        // A created session *launches* a browser onto the profile; an attached one takes no lock.
        // What has to survive is therefore the browser: converged on one per profile, launched once
        // and closed by Jack, with every call attaching by `cdpEndpoint`.
        //
        // That is a property of the *host*, so it is asked of the host and not of whether a
        // string happens to be configured — see [`browser_is_jacks`]. Written the other way round
        // (endpoint ⇒ skip), the live loopback shape had the server launch the browser, Jack never
        // attached, never owned it and never reaped it, and the next search died on
        // `ProcessSingleton` (#777 part A).
        //
        // **A failed launch must not lose the search when a server could still launch for us.**
        // Before #777 the server started the browser itself, so a search worked on any host whatever
        // Jack's own launch did. Owning the launch made that a precondition: a `/snap/bin/chromium`
        // that snap refuses to exec took a working search to nothing, when the server on the same
        // machine would have launched its own browser just as it always had. So a failure here falls
        // back to exactly the pre-change call — no `userDataDir`, no `cdpEndpoint`, nothing owned —
        // which is why both are passed as `None` below rather than keeping the profile.
        //
        // Only with an endpoint. With none, Jack also had to start the bundled Squire, so there is no
        // server-side browser to fall back to and the launch failure stays the error it is.
        //
        // The profile `create_dir_all` above is deliberately **not** part of this: a profile that
        // cannot be made is a loud fault (a session that silently forgets its cookies reads as
        // flaky sites), and the owning path never even began.
        let attach = if ours {
            match profile.as_deref() {
                // `attach_endpoint` covers touch, liveness and replacement under one lock, so two
                // searches cannot both converge after seeing the same dead port.
                Some(profile) => match self.browser_at(profile).and_then(|browser| {
                    browser
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .attach_endpoint(profile)
                }) {
                    Ok(attach) => Some(attach),
                    // Nothing is owned here, so there is no browser to reap and no profile worth
                    // naming: a failed `browser_at` never filled the slot.
                    Err(failure) if self.endpoint.is_some() => {
                        if self.launch_fell_back.set(()).is_ok() {
                            jack_provider::debug::log(&format!(
                                "websearch: could not launch Jack's own browser ({failure}); the \
                                 Squire server will launch instead, so this search loses the \
                                 persistent profile until a launch succeeds."
                            ));
                        }
                        None
                    }
                    Err(failure) => return Err(failure),
                },
                None => None,
            }
        } else {
            None
        };
        // A `userDataDir` alongside no `cdpEndpoint` describes a launch the *server* is doing, so it
        // would name a profile nothing attaches back to — and on the fallback path Jack owns nothing
        // to begin with. Dropping it is what makes the call byte-for-byte the pre-#777 one.
        let profile = if attach.is_none() && ours && self.endpoint.is_some() {
            None
        } else {
            profile
        };
        let text = self
            .call_tool(
                client,
                TOOL_CREATE_SESSION,
                Self::create_session_args(url, profile.as_deref(), attach.as_deref(), visibility),
            )
            .await?;
        // The reply names the binary it actually launched (Squire 1.34.12+). **Asserted, not merely
        // logged.** #555's first measurements were taken on Chrome for Testing because the fallback
        // was invisible apart from a log line nobody read, and a wrong browser silently produces
        // wrong results rather than an error. Squire 1.34.13 prefers installed Chrome and then a
        // distro Chromium, so a CfT line means this host has neither — which is a fact the operator
        // must be told, not a detail to bury.
        if let Some(binary) = Self::launched_binary(&text) {
            if is_chrome_for_testing(&binary) {
                return Err(format!(
                    "WebSearch: the browser is Chrome for Testing ({binary}), which sites treat as \
                     automation — so results measured on it are not trustworthy. Install Google \
                     Chrome or a Chromium package, or set {CHROME_ENV} to a real browser binary."
                ));
            }
            jack_provider::debug::log(&format!("websearch: web session launched on {binary}"));
        }
        Self::session_id(&text)
            .ok_or_else(|| format!("{TOOL_CREATE_SESSION} returned no session id: {text}"))
    }

    /// The `create_session` arguments, named so a test can pin them.
    ///
    /// Split out because the failure mode is a one-token edit: `headless` was once always `false`
    /// and is now `true` by default (#834), so flipping or dropping that field changes which browser
    /// the search runs on and no unit test would see it without this seam. `new_session` itself
    /// cannot be exercised without a live server, and the ruling it encodes is too easy to undo by
    /// accident to leave unpinned.
    ///
    /// The field is always **sent**, never omitted: Squire defaults it true by `opts.headless !==
    /// false` (`create-session.js:189`), so an omitted field would follow Squire's future behaviour
    /// instead of stating what #834 asked for. The one module-level builder
    /// [`create_session_args`] serves this path and the CLI's alike.
    ///
    /// **Binary identity is the second load-bearing field.** Since Squire 1.34.12 an explicit
    /// `channel`/`executablePath` *throws* instead of falling back (`create-session.js:472` and
    /// `:518`), while omitting both leaves the pre-1.34.12 behaviour: try installed Chrome, and on
    /// failure fall back to bundled Chromium — i.e. Chrome for Testing, which sites detect and which
    /// prints the "for automated testing" infobar. That fallback is silent apart from a log line, so
    /// a host with no Chrome measures a different browser without anything failing. The operator hit
    /// exactly this on the fleet host (#555): every measurement ran on Chrome for Testing.
    ///
    /// So when [`CHROME_ENV`] names a binary the request **pins** it — a stale or missing path is a
    /// loud error, which is the point. When it is unset nothing is pinned, because the standing
    /// #555 ruling is that WebSearch works on any machine with no setup; requiring Chrome everywhere
    /// would break that. The caller logs which binary the session reply named, so an unpinned host
    /// that silently fell back is visible in the result rather than invisible.
    ///
    /// `attach` is the `cdpEndpoint` of the browser Jack already runs (#777). It replaces a launch:
    /// an attaching session takes **no profile lock**, so any number of stateless calls share one
    /// browser. It is also why `userDataDir` is not sent alongside it — Squire documents the field as
    /// the profile for a *launched* browser and "not used when attached to the user's"
    /// (`create-session.ts:93`), so sending both would describe a launch that is not happening.
    ///
    /// `url` is still sent on the attach path, deliberately: the DataDome check keys off the initial
    /// url (`create-session.ts:690`) and not off the launch, so an attached session reaches the same
    /// typed `datadome_hard_block`. What attach *does* cost is Squire's one-shot engine switch — the
    /// patchright retry is guarded on `!attachedToUserBrowser` (`create-session.ts:1009`) — so a hard
    /// block is reported rather than retried. That is a finding, not a regression: it is still
    /// detected, still typed, and still raised only on a real block.
    #[must_use]
    fn create_session_args(
        url: Option<&str>,
        profile: Option<&Path>,
        attach: Option<&str>,
        visibility: Visibility,
    ) -> serde_json::Value {
        session_args_with(
            chrome_override().as_deref(),
            url,
            profile,
            attach,
            visibility,
        )
    }

    /// [`SquireHost::create_session_args`] with the binary injected.
    ///
    /// The environment is a parameter here rather than read inside, because a test that called
    /// `set_var` would race every other test in the same binary — the reason `debug_sink` and
    /// `spill` avoid mutating the process environment too. This keeps the seam pure, so the
    /// pinning rule can be asserted without touching global state.
    ///
    /// `url` is the page the first engine is about to read. It is passed so Squire's DataDome check
    /// actually runs (`create-session.js:690` is *inside* `if (initialUrl)`), which is the only
    /// place the typed `datadome_hard_block` error can be raised.
    ///
    /// `profile` is the persistent browser profile, or `None` when there is none to pass — see
    /// [`browser_profile_dir`] for why it is Jack's own directory and never a real browser profile.
    #[must_use]
    #[cfg(test)]
    fn create_session_args_for(
        chrome: Option<&str>,
        url: Option<&str>,
        profile: Option<&Path>,
        attach: Option<&str>,
        visibility: Visibility,
    ) -> serde_json::Value {
        session_args_with(chrome, url, profile, attach, visibility)
    }

    /// The host's browser for `profile`, converging on one on first use.
    ///
    /// Held across calls because a stateless Squire has no session to hold it: the page a search
    /// opened has to outlive the call that opened it, which is what lets `solve` still see the
    /// captcha it is asked to clear.
    #[cfg(feature = "webfetch")]
    fn browser_at(
        &self,
        profile: &Path,
    ) -> Result<Arc<Mutex<crate::websearch_browser::Browser>>, String> {
        let mut slot = self.browser.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = slot.as_ref() {
            return Ok(Arc::clone(existing));
        }
        let fresh = Arc::new(Mutex::new(crate::websearch_browser::Browser::new(
            crate::websearch_browser::Browser::converge(profile)?,
        )));
        *slot = Some(Arc::clone(&fresh));
        drop(slot);
        Self::sweep_idle(
            profile.to_path_buf(),
            Arc::downgrade(&fresh),
            &self.browser,
            Arc::clone(&self.session),
        );
        Ok(fresh)
    }

    /// Close an owned browser once it has sat unused past [`Browser::idle_window`].
    ///
    /// A thread rather than a timer per search: nothing may hold the search up, and the browser has
    /// to be closed even when no further search ever comes — that is exactly the operator's case, a
    /// session that searched once and went quiet. The slot is cleared **first** so a concurrent
    /// search converges on a fresh browser instead of attaching to the one being killed; the handle
    /// is dropped last, which is what actually stops the process.
    ///
    /// Only an owned browser is swept. One Jack merely attached to is the operator's, and closing it
    /// would look like a crash behind their back.
    #[cfg(feature = "webfetch")]
    fn sweep_idle(
        profile: std::path::PathBuf,
        weak: std::sync::Weak<Mutex<crate::websearch_browser::Browser>>,
        slot: &Arc<Mutex<Option<Arc<Mutex<crate::websearch_browser::Browser>>>>>,
        session: Arc<Mutex<Option<String>>>,
    ) {
        let slot = Arc::clone(slot);
        let window = crate::websearch_browser::Browser::idle_window();
        // A coarse tick: the window is measured in minutes, so 5s of latency is nothing next to a
        // browser left running by mistake.
        let tick = Duration::from_secs(5)
            .min(window / 4)
            .max(Duration::from_millis(50));
        let spawned = std::thread::Builder::new()
            .name("websearch-idle".to_string())
            .spawn(move || loop {
                std::thread::sleep(tick);
                let Some(browser) = weak.upgrade() else {
                    // The host dropped; its own `Drop` has already stopped the browser.
                    return;
                };
                if !browser.lock().unwrap_or_else(|e| e.into_inner()).expired() {
                    continue;
                }
                let mut held = slot.lock().unwrap_or_else(|e| e.into_inner());
                // Stale pair: a later `browser_at` already replaced this one.
                match held.as_ref() {
                    Some(current) if Arc::ptr_eq(current, &browser) => {}
                    _ => return,
                }
                *held = None;
                drop(held);
                // A session belongs to the browser it was created in, so it cannot outlive it: left
                // set, the next search would address the dead one instead of creating a session.
                *session.lock().unwrap_or_else(|e| e.into_inner()) = None;
                jack_provider::debug::log(&format!(
                    "websearch: closing the browser for {} after {}s idle (it is Jack's own; a \
                     browser Jack did not launch is never closed)",
                    profile.display(),
                    window.as_secs()
                ));
                // Dropping the last handle runs `Browser`'s teardown, which kills the child and its
                // private display.
                drop(browser);
                return;
            });
        if let Err(e) = spawned {
            // Not fatal: the browser still works, it just lives until the host goes.
            jack_provider::debug::log(&format!(
                "websearch: could not start the idle sweep ({e}); the browser will be closed only \
                 when Jack exits"
            ));
        }
    }

    /// The session to act in, creating one only when there is none, and reporting whether the
    /// session was **just created pointed at `url`**.
    ///
    /// See [`SquireHost::session`]: Squire's web tools address the server's *active* session, so a
    /// call that opened a new one would move the active pointer (`session-store.js:98`) and act on
    /// a blank page. Reusing the one we created keeps the page — and therefore the captcha — in
    /// front of the solver.
    ///
    /// **Why the URL is passed to `create_session` at all.** Squire's DataDome check runs only when
    /// it is given an initial URL (`create-session.js:690`, *inside* `if (initialUrl)`); the
    /// `navigate` tool performs no detection. A session created blank therefore never reaches the
    /// typed `datadome_hard_block` error, and the engine-level fallback would be dead code. Passing
    /// the page the first engine is about to read is what makes it reachable. The second element is
    /// `true` only for a freshly created session, so the caller can skip a redundant navigate.
    async fn session(
        &self,
        client: &reqwest::Client,
        url: Option<&str>,
    ) -> Result<(String, bool), String> {
        if let Some(existing) = self.session.lock().expect("session lock").clone() {
            return Ok((existing, false));
        }
        let created = self.new_session(client, url).await?;
        *self.session.lock().expect("session lock") = Some(created.clone());
        Ok((created, url.is_some()))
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

    /// The address the page is actually on, read from the page itself.
    ///
    /// `location.href`, not the navigate reply — see [`SquireHost::navigate`] for why the reply is
    /// no evidence at all. Empty when the probe cannot be read as an object with a `url`.
    async fn current_page(
        &self,
        client: &reqwest::Client,
        session: &str,
    ) -> Result<(String, String), String> {
        let text = self
            .evaluate(client, session, Self::probe_expression())
            .await?;
        let value: Value = serde_json::from_str(text.trim())
            .map_err(|e| format!("the page probe was not JSON ({e}): {}", first_line(&text)))?;
        let url = value
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        Ok((url, text))
    }

    /// Put `url` in front of the reader on `session`, and **prove it got there** (#907).
    ///
    /// A navigate whose reply is discarded is not evidence: measured live, one did nothing and the
    /// previous search's OWASP page stayed in front, so `classify_page`/`parse_hits` read the wrong
    /// query's results — perfectly formed hits, for the wrong question. The check is therefore the
    /// page's own `location.href` against the URL asked for, and it escalates rather than trusting:
    ///
    /// 1. navigate, then compare — the ordinary case passes on the first probe;
    /// 2. one re-navigate, then compare again (a dropped or raced navigation often lands the second
    ///    time);
    /// 3. drop the stored session and create a fresh one **at `url`**, then compare again. A
    ///    session whose page will not follow is replaced rather than read.
    ///
    /// The two failures are kept apart because they read differently to the model: a browser that
    /// is not there is [`Landing::Transport`] (§7's "search is down"), while a browser that is
    /// there and showing the wrong page is [`Landing::Mismatch`] (the page did not arrive, §6.1) —
    /// and only the second one is Jack's own bug worth naming loudly.
    async fn land_on(&self, client: &reqwest::Client, session: &str, url: &str) -> Landing {
        let mut session = session.to_string();
        let mut last = String::new();
        for attempt in 0..3 {
            if attempt < 2 {
                if let Err(detail) = self.navigate(client, &session, url).await {
                    return Landing::Transport(detail);
                }
            } else {
                // Third: the page will not follow on this session, so replace the session — the
                // successor was created *at* the URL, with the DataDome check that implies. The
                // stored id is dropped first so a later `solve` cannot act on the dead one.
                *self.session.lock().expect("session lock") = None;
                match self.new_session(client, Some(url)).await {
                    // A replacement session's own failure is classified the same way the first
                    // one would be: a DataDome block is an engine block, not a broken browser.
                    Err(detail) => {
                        return match session_failure(detail) {
                            Answer::Unreachable { detail } => Landing::Transport(detail),
                            other => Landing::Blocked(other),
                        }
                    }
                    Ok(fresh) => {
                        session = fresh;
                        *self.session.lock().expect("session lock") = Some(session.clone());
                    }
                }
            }
            let (seen, probe) = match self.current_page(client, &session).await {
                Ok(page) => page,
                Err(detail) => return Landing::Transport(detail),
            };
            if is_the_requested_page(url, &seen) {
                // The probe already carries what classification needs, so it is returned rather
                // than asking the page the same question a second time.
                return Landing::Landed { probe, session };
            }
            last = seen;
        }
        Landing::Mismatch(format!(
            "the browser would not show the requested page — asked for {url}, the page stayed on \
             {} even after a re-navigate and a fresh session, so its hits would be another \
             query's. Refusing to read them.",
            if last.is_empty() {
                "an address it would not report".to_string()
            } else {
                last
            }
        ))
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

/// **Reaping at session end, not only on the idle sweep (#777 part A).**
///
/// The idle sweep closes an owned browser after two minutes of no searches, which is exactly the
/// wrong time window for a session that searched once and then went quiet — the window and the
/// profile lock then live until the process happens to outlive them. The host is the object the
/// session drops, so dropping it is where the browser is let go.
///
/// Letting go of the last handle is what runs [`crate::websearch_browser::Browser`]'s teardown: the
/// child is killed, its `DevToolsActivePort` removed and only then its private display dropped. An
/// [`crate::websearch_browser::Inner::Theirs`] browser (the operator's own Chrome) is merely
/// detached from, never killed, so this reaps precisely what Jack opened.
///
/// The idle sweep only holds a `Weak`, so it stops on its next tick once this has run rather than
/// outliving the host. The session is cleared with the browser because a session id belongs to the
/// browser it was created in.
///
/// **The drop is per SESSION, not per search — verified, and it is what makes this a fix.** A
/// `WebSearch` is registered once into the session's `ToolSet` as an `Arc`, and that set is built
/// once by `prepare`, before the event loop of both drivers, so the tool — and the `SquireHost` it
/// holds — lives as long as the session and the browser survives every search in it. Had the tool
/// been constructed per call, this `Drop` would reap the browser between searches and lose
/// converge-on-one-browser entirely.
#[cfg(feature = "webfetch")]
impl Drop for SquireHost {
    fn drop(&mut self) {
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Taken out (not merely cleared) so the last handle is dropped here, outside the lock.
        let held = self
            .browser
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(browser) = held {
            jack_provider::debug::log(
                "websearch: session end — releasing the browser Jack owns (the idle sweep only \
                 covers a quiet session; a browser Jack merely attached to is left running)",
            );
            drop(browser);
        }
    }
}

#[async_trait]
impl BrowserHost for SquireHost {
    /// Forward the one-shot #834 notice to the inherent store.
    ///
    /// Without this the trait default answers `None` and the fallback sentence is armed and then
    /// silently dropped — the operator never hears it (it is the one half of #834 that lives here).
    #[cfg(feature = "webfetch")]
    fn take_notice(&self) -> Option<String> {
        SquireHost::take_notice(self)
    }

    /// Arm the notice. Forwarded for the same reason.
    #[cfg(feature = "webfetch")]
    fn set_notice(&self, notice: String) {
        SquireHost::set_notice(self, notice);
    }

    /// Arm the start watch. Forwarded for the same reason: the tool holds this host as
    /// `Arc<dyn BrowserHost>`, so the inherent method alone would be shadowed by the no-op default
    /// and the start would never see the call's own line channel or stop signal (#1053).
    #[cfg(feature = "webfetch")]
    fn watch_start(&self, watch: crate::start_watch::StartWatch) {
        SquireHost::watch_start(self, watch);
    }

    /// One search, with no visibility retry of its own.
    ///
    /// The retry lives in [`search_with_visibility_fallback`] (driven by the tool) and not here, so
    /// there is exactly ONE place that decides to open a visible browser and exactly one place that
    /// announces it. This method only performs a single attempt and reports the refusal.
    #[cfg(feature = "webfetch")]
    async fn search(&self, engine: Engine, query: &str) -> Answer {
        self.search_once(engine, query).await
    }

    /// Without the `webfetch` feature there is no HTTP client: the host is unreachable, and §7's
    /// failure text says which build fact that is rather than pretending a browser was asked.
    #[cfg(not(feature = "webfetch"))]
    async fn search(&self, _engine: Engine, _query: &str) -> Answer {
        Answer::Unreachable {
            detail: "this build has no HTTP client (enable the `webfetch` feature)".to_string(),
        }
    }

    /// Whether this host has already taken the visible fallback (#834).
    #[cfg(feature = "webfetch")]
    fn visible(&self) -> bool {
        self.visible.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Open a visible browser in place of the refused headless one (#834).
    ///
    /// The flag is raised **before** the teardown so a concurrent search does not reopen headless.
    /// Both the session and the browser handle are dropped: a session belongs to the browser it was
    /// created in, and the next `search` must converge on a fresh, visible launch rather than
    /// attach the old one.
    #[cfg(feature = "webfetch")]
    async fn go_visible(&self) {
        if self
            .visible
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.browser.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Ask Squire's solver to clear the captcha on the page it is showing.
    ///
    /// Three things here are measured facts about Squire's solver, not styling:
    ///
    /// 1. **`provider: "auto"`** is passed explicitly (it is also the default) so the solver
    ///    dispatches on what is actually on the page: a Google reCAPTCHA widget goes to the
    ///    reCAPTCHA solver, and a rotation dial to the dial solver when `dial` is supplied. No
    ///    provider is hardcoded, because this side does not know which challenge it is looking at.
    ///    The reCAPTCHA solver ships in **1.34.7**, and the floor is **1.34.13**. `provider: "auto"`
    ///    is still the right call even though 1.34.9+ also advertises a separate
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
        if let Err(detail) = self.session(&client, None).await {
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
                // The captcha tools are registered BY DEFAULT on the floor release (1.34.13), so an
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

impl SquireHost {
    /// One search attempt over the session, with the browser in whatever state it is now.
    ///
    /// Split out of [`BrowserHost::search`] so the #834 retry can run exactly this again on a
    /// visible browser without the outer function's decision logic running twice.
    #[cfg(feature = "webfetch")]
    async fn search_once(&self, engine: Engine, query: &str) -> Answer {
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
        let url = engine.query_url(query);
        let (session, opened_on_url) = match self.session(&client, Some(url.as_str())).await {
            Ok(session) => session,
            // A DataDome hard block arrives here as a typed error, and it is an engine-level
            // block rather than an unreachable browser — see `session_failure`.
            Err(detail) => return session_failure(detail),
        };
        // A freshly created session was opened *at* `url`, so navigating again would reload the
        // same page for nothing — but "opened at" is Squire's claim, not evidence, so the page is
        // still probed and compared. A reused session has to be sent to `url` — and a navigate
        // whose reply is discarded is no evidence either (#907: see `navigate`), so nothing below
        // may read the page until it is PROVEN to be the requested one.
        let landing = if opened_on_url {
            match self.current_page(&client, &session).await {
                Ok((seen, probe)) if is_the_requested_page(&url, &seen) => Landing::Landed {
                    probe,
                    session: session.clone(),
                },
                // The session did not land on the query (a previous session's page despite the
                // fresh id, or a redirect off it): fall through to the escalating guard.
                _ => self.land_on(&client, &session, &url).await,
            }
        } else {
            self.land_on(&client, &session, &url).await
        };
        let (probe, session) = match landing {
            Landing::Landed { probe, session } => (probe, session),
            Landing::Transport(detail) => return Answer::Unreachable { detail },
            Landing::Blocked(answer) => return answer,
            // A browser that is there and showing the wrong page is a page that did not arrive,
            // so the status is the mismatch itself and §6.1's text renders it without inventing
            // an HTTP status.
            Landing::Mismatch(detail) => {
                return Answer::PageFailed {
                    status: detail,
                    url,
                }
            }
        };
        // #555/#834: ask the page whether it can see this is a robot, BEFORE spending an engine on
        // it. A browser that fails is refused rather than sent, and `search` turns that refusal
        // into the one visible retry. The check runs on the first page only — the browser does not
        // change mid-session, and re-asking every engine would turn a one-off probe fault into a
        // repeated cost.
        if let Some(detail) = self.check_headless(&client, &session).await {
            return Answer::Headless { detail };
        }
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
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    /// A host that answers from a script, so every §9.1 rule is exercised with no browser.
    #[derive(Debug)]
    struct FakeHost {
        answers: Mutex<Vec<Answer>>,
        solves: Mutex<Vec<SolveOutcome>>,
        asked: Mutex<Vec<Engine>>,
        endpoint: String,
        /// #834: the visible flag and its one-shot notice, so the fallback loop is drivable here.
        visible: std::sync::atomic::AtomicBool,
        notice: Mutex<Option<String>>,
        /// How many times the host was asked to reopen visible — the anti-loop evidence.
        went_visible: std::sync::atomic::AtomicUsize,
    }

    impl FakeHost {
        fn new(answers: Vec<Answer>, solves: Vec<SolveOutcome>) -> Arc<Self> {
            Arc::new(Self {
                answers: Mutex::new(answers),
                solves: Mutex::new(solves),
                asked: Mutex::new(Vec::new()),
                endpoint: "http://stub.invalid:8477/sse".to_string(),
                visible: std::sync::atomic::AtomicBool::new(false),
                notice: Mutex::new(None),
                went_visible: std::sync::atomic::AtomicUsize::new(0),
            })
        }

        #[cfg(feature = "webfetch")]
        fn went_visible(&self) -> usize {
            self.went_visible.load(std::sync::atomic::Ordering::Relaxed)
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

        fn visible(&self) -> bool {
            self.visible.load(std::sync::atomic::Ordering::Relaxed)
        }

        async fn go_visible(&self) {
            self.went_visible
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.visible
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }

        fn take_notice(&self) -> Option<String> {
            self.notice.lock().unwrap().take()
        }

        fn set_notice(&self, notice: String) {
            *self.notice.lock().unwrap() = Some(notice);
        }
    }

    /// The inverse of [`Attempt::line`], so a test reasons over the record the model's run wrote.
    fn parse_record_line(line: &str) -> Option<Attempt> {
        let body = line.strip_prefix(RECORD_PREFIX)?;
        let mut engine = None;
        let mut challenge = None;
        let mut solve = None;
        let mut fallback = None;
        let mut reason = None;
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
                "reason" => {
                    reason = Some(match value {
                        "none" => Reason::None,
                        "operator-violation" => Reason::OperatorViolation,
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
            // Absent `reason=` is `Reason::None`: the field appears only when it applies, so its
            // absence must parse rather than make the line a miss.
            reason: reason.unwrap_or(Reason::None),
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
            reason: Reason::None,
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
                reason: Reason::None,
            },
            Attempt {
                engine: Engine::Bing,
                challenge: Challenge::None,
                solve: Solve::NotNeeded,
                fallback: true,
                reason: Reason::None,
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
                reason: Reason::None,
            },
            Attempt {
                engine: Engine::Bing,
                challenge: Challenge::None,
                solve: Solve::NotNeeded,
                fallback: true,
                reason: Reason::None,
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
                reason: Reason::None,
            },
            Attempt {
                engine: Engine::Bing,
                challenge: Challenge::None,
                solve: Solve::NotNeeded,
                fallback: true,
                reason: Reason::None,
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
            Outcome::Error { message, .. } => {
                assert!(message.contains("rate limit"), "{message}");
                assert!(message.contains("google"), "names the engine: {message}");
                assert!(message.contains("Retry in"), "states the wait: {message}");
            }
            other => panic!("a refusal is an error, never an empty list: {other:?}"),
        }
    }

    #[test]
    fn a_capped_result_list_marks_its_cut_and_counts_truly() {
        let none = Constraints::default();
        let filtered = filter_hits(hits(23), &[], &[], &none);
        assert_eq!(filtered.shown.len(), MAX_RESULTS);
        assert_eq!(filtered.total, 23, "the marker's total is the real one");
        let out = render("rust", &filtered.shown, filtered.total, &[], &[], None);
        assert!(
            out.contains("showing 8 of 23 results; 15 more results omitted"),
            "{out}"
        );

        // A list under the cap says nothing about omissions: an invented marker is a false cut.
        let small = filter_hits(hits(3), &[], &[], &none);
        let out = render("rust", &small.shown, small.total, &[], &[], None);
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
            Outcome::Error { message, .. } => {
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
            Outcome::Error { message, .. } => {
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

    /// A real HTTP server that behaves like Squire's FastMCP transport (#907): any request without
    /// an `Mcp-Session-Id` is `400 No valid session ID provided`; `initialize` issues one.
    ///
    /// Spawned on a thread rather than mocked at the `reqwest` seam, because the defect WAS a wire
    /// detail — the client sent a bare `tools/call` — and a mock would let the same mistake pass.
    #[cfg(feature = "webfetch")]
    fn fake_session_server() -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let tool_calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&tool_calls);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut len = 0usize;
                let mut session = None;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let line = line.trim_end();
                    // header names are case-insensitive and hyper sends them lowercased
                    let (name, value) = match line.split_once(':') {
                        Some((name, value)) => (name.to_ascii_lowercase(), value.trim()),
                        None => (String::new(), ""),
                    };
                    if name == "mcp-session-id" {
                        session = Some(value.to_string());
                    }
                    if name == "content-length" {
                        len = value.parse().unwrap_or(0);
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let mut body = vec![0u8; len];
                use std::io::Read;
                if reader.read_exact(&mut body).is_err() {
                    continue;
                }
                let body = String::from_utf8_lossy(&body).to_string();
                let is_initialize = body.contains("\"initialize\"");
                let reply = if is_initialize {
                    // The specified shape: the id comes back on the response, not in the body.
                    let head = "HTTP/1.1 200 OK\r\nMcp-Session-Id: sess-1\r\n\
                                content-type: application/json\r\ncontent-length: {n}\r\n\r\n";
                    let payload =
                        json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2024-11-05"}})
                            .to_string();
                    head.replace("{n}", &payload.len().to_string()) + &payload
                } else if session.as_deref() != Some("sess-1") {
                    let payload = json!({"jsonrpc":"2.0","id":1,
                        "error":{"code":-32000,"message":"Bad Request: No valid session ID provided"}})
                    .to_string();
                    format!(
                        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{payload}",
                        payload.len()
                    )
                } else if body.contains("notifications/initialized") {
                    "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n".to_string()
                } else {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let payload = json!({"jsonrpc":"2.0","id":1,"result":{"content":[
                        {"type":"text","text":"# ok\n\n- [A](https://example.com/a) — alpha"}]}})
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{payload}",
                        payload.len()
                    )
                };
                // #907: these mocks answer ONE request per connection and then drop the socket,
                // but reqwest pools the socket and will reuse it for the next RPC. A reused
                // connection that the mock has already let go of is what made `search` report
                // "the browser server did not answer" at random. Saying so in the reply keeps
                // the two ends agreed: no reuse, one fresh accept per request, every time.
                let reply = close_connection(reply);
                stream.write_all(reply.as_bytes()).ok();
            }
        });
        (format!("http://127.0.0.1:{port}/sse"), tool_calls)
    }

    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn the_client_handshakes_and_keeps_the_session_id_on_every_call() {
        // THE #907 regression. Measured on the wire against a healthy Squire: Jack sent
        // `tools/call` with no `initialize`, no `Mcp-Session-Id` and no
        // `notifications/initialized`, and the server answered `400 No valid session ID provided`,
        // which Jack reported as "could not reach its browser server". A server that rejects every
        // session-less request must still yield results.
        let (endpoint, tool_calls) = fake_session_server();
        let host = SquireHost::with_endpoint(&endpoint);
        // `new_session` reads the id out of a `create_session` message; drive the transport
        // directly so the test is about the handshake, not Squire's browser.
        let client = reqwest::Client::new();
        let value = host
            .rpc(
                &client,
                "tools/call",
                json!({"name":"create_session","arguments":{}}),
            )
            .await
            .expect("a session-less request must be handshaken, not rejected");
        assert!(
            value.get("content").is_some(),
            "the hand-written reply reached the caller: {value:?}"
        );
        assert_eq!(
            tool_calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "one accepted tools/call, i.e. the retry loop did not spin"
        );
        // The id is held, so a second call reuses the handshake rather than starting a new one.
        host.rpc(&client, "tools/call", json!({"name":"x","arguments":{}}))
            .await
            .expect("the held session is reused");
        let session = host.mcp.lock().await;
        match &*session {
            McpHandshake::Ready(Some(id)) => assert_eq!(id, "sess-1"),
            other => panic!("the handshake must hold the issued id: {other:?}"),
        }
    }

    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_stateless_server_is_used_without_an_id_and_not_re_initialized() {
        // The operator stopgap (#907): Squire run with `FASTMCP_STATELESS=true` completes the
        // handshake but issues no id, and accepts session-less calls. That must keep working —
        // treating "no id" as a failure would break the documented workaround.
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let initializes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&initializes);
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                let mut len = 0usize;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let line = line.trim_end();
                    if let Some(value) = line.strip_prefix("content-length:") {
                        len = value.trim().parse().unwrap_or(0);
                    }
                    if line.is_empty() {
                        break;
                    }
                }
                let mut body = vec![0u8; len];
                use std::io::Read;
                if reader.read_exact(&mut body).is_err() {
                    continue;
                }
                let body = String::from_utf8_lossy(&body).to_string();
                let reply = if body.contains("\"initialize\"") {
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // No `Mcp-Session-Id` at all: stateless.
                    let payload = json!({"jsonrpc":"2.0","id":1,"result":{}}).to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{payload}",
                        payload.len()
                    )
                } else if body.contains("notifications/initialized") {
                    "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n".to_string()
                } else {
                    let payload = json!({"jsonrpc":"2.0","id":1,"result":{"content":[
                        {"type":"text","text":"# ok\n\n- [A](https://example.com/a) — alpha"}]}})
                    .to_string();
                    format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{payload}",
                        payload.len()
                    )
                };
                // #907: these mocks answer ONE request per connection and then drop the socket,
                // but reqwest pools the socket and will reuse it for the next RPC. A reused
                // connection that the mock has already let go of is what made `search` report
                // "the browser server did not answer" at random. Saying so in the reply keeps
                // the two ends agreed: no reuse, one fresh accept per request, every time.
                let reply = close_connection(reply);
                stream.write_all(reply.as_bytes()).ok();
            }
        });
        let host = SquireHost::with_endpoint(format!("http://127.0.0.1:{port}/sse"));
        let client = reqwest::Client::new();
        for _ in 0..2 {
            host.rpc(&client, "tools/call", json!({"name":"x","arguments":{}}))
                .await
                .expect("a stateless server answers without an id");
        }
        assert_eq!(
            initializes.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "a stateless handshake is held as Ready(None), not redone per call"
        );
        assert!(matches!(*host.mcp.lock().await, McpHandshake::Ready(None)));
    }

    #[test]
    #[cfg(feature = "webfetch")]
    fn a_disowned_session_is_retried_once_but_an_unrelated_400_is_not() {
        // A 404 is the specified "session gone" signal; Squire's FastMCP answers a 400 with the
        // session wording instead. Both must re-initialize, and nothing else may.
        assert!(session_was_disowned(404, ""));
        assert!(session_was_disowned(
            400,
            "Bad Request: No valid session ID provided"
        ));
        assert!(!session_was_disowned(400, "Bad Request: malformed JSON"));
        assert!(!session_was_disowned(500, "No valid session ID provided"));
    }

    #[test]
    #[cfg(feature = "webfetch")]
    fn the_node_floor_is_22_and_it_is_checked_not_assumed() {
        // #907's first defect: Squire crashes on Node 20 with `ERR_REQUIRE_ESM`, and that used to
        // read as a 300 s timeout. The check runs before the spawn.
        use crate::bundled_squire::{node_is_new_enough, node_major};
        assert_eq!(node_major("v20.15.0"), Some(20));
        assert_eq!(node_major("v22.12.0"), Some(22));
        assert!(node_is_new_enough("v22.12.0"));
        assert!(node_is_new_enough("v26.1.0"));
        assert!(!node_is_new_enough("v20.15.0"), "the reported version");
        assert!(!node_is_new_enough("v18.20.4"));
        assert!(
            !node_is_new_enough("not-a-version"),
            "unreadable is too old"
        );
    }

    #[test]
    #[cfg(feature = "webfetch")]
    fn the_old_node_error_names_the_version_the_floor_and_the_way_out() {
        let msg = crate::bundled_squire::old_node_error("v20.15.0", "node");
        assert!(msg.contains("v20.15.0"), "names what was found: {msg}");
        assert!(msg.contains("22"), "names the floor: {msg}");
        assert!(msg.contains("PATH"), "says how to fix it: {msg}");
        assert!(
            msg.contains("ERR_REQUIRE_ESM"),
            "explains the symptom: {msg}"
        );
    }

    #[test]
    #[cfg(feature = "webfetch")]
    fn a_dead_child_reports_its_status_and_stderr_at_once() {
        // #907's second defect: the crash is carried in the message instead of being swallowed
        // until the 300 s budget runs out.
        let msg = crate::bundled_squire::child_died_error(
            "http://127.0.0.1:18400/sse",
            "exit status: 1",
            "Error [ERR_REQUIRE_ESM]: require() of ES Module",
        );
        assert!(msg.contains("exit status: 1"), "names the status: {msg}");
        assert!(msg.contains("ERR_REQUIRE_ESM"), "carries stderr: {msg}");
        assert!(
            msg.contains("http://127.0.0.1:18400/sse"),
            "names the endpoint: {msg}"
        );
        // A silent death still says so rather than ending the sentence at a comma.
        let silent = crate::bundled_squire::child_died_error("http://x/sse", "exit 9", "  ");
        assert!(silent.contains("nothing on stderr"), "{silent}");
    }

    #[tokio::test]
    async fn an_unreachable_host_says_search_is_down_and_forbids_guessing_an_endpoint() {
        // #907's third defect: after a bare failure the model invented a local SearXNG. The result
        // must say search is unavailable and that no other backend exists here.
        let host = quick(Answer::Unreachable {
            detail: "connection refused".to_string(),
        });
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host);
        match tool.call(json!({ "query": "rust" }), &ctx()).await {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("UNAVAILABLE"),
                    "states it plainly: {message}"
                );
                assert!(
                    message.contains("SearXNG"),
                    "names the backend the model invented: {message}"
                );
                assert!(
                    message.contains("Do not go looking"),
                    "tells it not to guess: {message}"
                );
                assert!(
                    message.contains("WebFetch"),
                    "names the one legal fallback: {message}"
                );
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
            Outcome::Error { message, .. } => {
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
        let none = Constraints::default();
        let filtered = filter_hits(all.clone(), &["example.com".into()], &[], &none);
        assert_eq!(
            filtered.shown.len(),
            1,
            "only the example.com mirror: {:?}",
            filtered.shown
        );
        assert_eq!(filtered.total, 1);
        assert_eq!(filtered.shown[0].title, "Docs mirror");

        let filtered = filter_hits(all.clone(), &[], &["example.net".into()], &none);
        assert_eq!(filtered.shown.len(), 2);
        assert!(filtered
            .shown
            .iter()
            .all(|h| !h.url.contains("example.net")));

        let filtered = filter_hits(
            all,
            &["example.com".into()],
            &["docs.example.com".into()],
            &none,
        );
        assert!(
            filtered.shown.is_empty(),
            "blocked-domain wins over allowed"
        );
        assert_eq!(filtered.total, 0, "the marker's total is post-filter");
    }

    // ---- the query's own operators, read not edited (#555 operator ruling) --------------------

    #[test]
    fn the_queries_own_operators_are_derived_without_being_edited() {
        let c = Constraints::from_query("rust async site:github.com -site:gist.github.com");
        assert_eq!(c.sites, vec!["github.com".to_string()]);
        assert_eq!(c.excluded_sites, vec!["gist.github.com".to_string()]);
        assert!(!c.is_empty());

        // A grouped spelling is what a model writes when it pins two sites: the bracket and the
        // `OR` must not hide either arm, or half the constraint would go unchecked.
        let grouped = Constraints::from_query("(site:a.example OR site:b.example) rust");
        assert_eq!(
            grouped.sites,
            vec!["a.example".to_string(), "b.example".to_string()]
        );

        // A query that pins nothing states nothing: no operator is not a free pass.
        assert!(Constraints::from_query("rust release").is_empty());
    }

    #[test]
    fn a_result_satisfies_the_operators_only_on_the_pinned_host() {
        let c = Constraints::from_query("site:github.com -site:gist.github.com");
        assert!(c.satisfied_by("https://github.com/rust-lang/rust"));
        assert!(
            c.satisfied_by("https://docs.github.com/x"),
            "a subdomain of the pinned host still satisfies site:"
        );
        assert!(
            !c.satisfied_by("https://gist.github.com/x"),
            "an excluded subdomain loses to the inclusion — -site: is a real constraint"
        );
        assert!(!c.satisfied_by("https://example.com/x"));
        assert!(
            !c.satisfied_by("not a url"),
            "an unparseable URL cannot satisfy anything"
        );
    }

    #[tokio::test]
    async fn an_engine_that_ignores_the_operator_moves_to_the_next_one_and_says_so() {
        // The mechanism, exercised with a Google that returns off-site results. Google is *not*
        // expected to do that any more — `query_url` sends `udm=14`, which is what makes the
        // operator bind (see `honours_operators`) — but a surface can start ignoring it again, and
        // then this is what must happen: report the engine change and move to one that honours it.
        // So the fake keeps answering for Google even though `honours_operators(Google)` is now
        // true; the violation is detected from the results, not assumed from the engine name.
        let off_site = vec![Hit {
            title: "elsewhere".to_string(),
            url: "https://example.com/x".to_string(),
            snippet: String::new(),
        }];
        let on_site = vec![Hit {
            title: "rust".to_string(),
            url: "https://github.com/rust-lang/rust".to_string(),
            snippet: String::new(),
        }];
        let host = FakeHost::new(
            vec![Answer::Results(off_site), Answer::Results(on_site)],
            Vec::new(),
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host.clone());
        let out = tool
            .call(json!({ "query": "rust async site:github.com" }), &ctx())
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("Brave honoured the operator, so the search succeeded: {out:?}");
        };
        assert_eq!(
            host.asked(),
            vec![Engine::Google, Engine::Brave],
            "Bing has no measured verdict on site:, so it is skipped rather than asked"
        );
        assert!(
            content.contains("github.com"),
            "the answer is the on-site result: {content}"
        );
        assert!(
            content.contains("ignored"),
            "the engine change is reported as an engine change, with why: {content}"
        );
        let record = FakeHost::records(&out);
        assert!(
            record
                .iter()
                .any(|a| a.engine == Engine::Google && a.reason == Reason::OperatorViolation),
            "the abandonment is named in the record: {record:?}"
        );
        assert!(fallback_is_legal(&record), "{record:?}");
    }

    #[tokio::test]
    async fn a_result_that_ignores_the_operator_is_dropped_and_counted() {
        let mixed = vec![
            Hit {
                title: "rust".to_string(),
                url: "https://github.com/rust-lang/rust".to_string(),
                snippet: String::new(),
            },
            Hit {
                title: "elsewhere".to_string(),
                url: "https://example.com/x".to_string(),
                snippet: String::new(),
            },
        ];
        let host = FakeHost::new(vec![Answer::Results(mixed)], Vec::new());
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host.clone());
        let out = tool
            .call(json!({ "query": "rust site:github.com" }), &ctx())
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("{out:?}");
        };
        assert_eq!(
            host.asked(),
            vec![Engine::Google],
            "one satisfying result means Google did not ignore the operator"
        );
        assert!(
            content.contains("1 of 2 result(s) did not satisfy"),
            "a dropped result is never silent: {content}"
        );
        assert!(
            !content.contains("example.com"),
            "the violating row is not shown: {content}"
        );
    }

    #[tokio::test]
    async fn when_every_engine_ignores_the_operator_it_is_not_reported_as_no_results() {
        let off = || {
            vec![Hit {
                title: "elsewhere".to_string(),
                url: "https://example.com/x".to_string(),
                snippet: String::new(),
            }]
        };
        let host = FakeHost::new(
            vec![
                Answer::Results(off()),
                Answer::Results(off()),
                Answer::Results(off()),
            ],
            Vec::new(),
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host.clone());
        let out = tool
            .call(json!({ "query": "rust site:github.com" }), &ctx())
            .await;
        let Outcome::Ok { content, .. } = &out else {
            panic!("a page that returned results is an answer, not an error: {out:?}");
        };
        assert_eq!(
            host.asked(),
            vec![Engine::Google, Engine::Brave, Engine::DuckDuckGo],
            "the escalation walks the measured-honouring engines in §3 order"
        );
        assert!(
            content.starts_with("0 usable result(s)"),
            "the page WAS non-empty, so this must not read as an empty web: {content}"
        );
        assert!(
            !content.contains("No results"),
            "§6.1: an empty web is not the same finding as ignored operators: {content}"
        );
        assert!(content.contains("github.com"), "{content}");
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
            "https://www.google.com/search?q=rust%20release&udm=14",
            "the web-only surface is what applies `site:` — see `Engine::query_url`"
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
            .expect("the Google results URL keeps its `q=` parameter")
            .split_once("&udm=14")
            .expect("the Google URL carries the web-only surface after `q=`")
            .0;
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
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#897): {path} is absent (a publish-export tree prunes conformance/), so the \
                 captured-SERP redirect check cannot run; it did NOT pass vacuously"
            );
            return;
        };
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
        // Measured against the live fleet host: it runs Squire **1.34.5**, whose only captcha solver is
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

    // The default visibility, pinned because nothing else can see it: the builder must always send
    // `headless` ITSELF, and send `true`. Squire defaults the field true by `opts.headless !== false`,
    // so an omitted field would silently track Squire's future behaviour instead of stating #834's
    // ruling — and creating a session needs a live server, so no other unit test would notice.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_session_is_created_headless_by_default() {
        let args = create_session_args(None, None, None, Visibility::Headless);
        assert_eq!(args["platform"], "web", "the web platform is required");
        assert_eq!(
            args["headless"], true,
            "headless must be sent explicitly and true: #834 made headless the DEFAULT (it reverses \
             #555), and Squire's own default must not be the thing that decides it"
        );
        // Explicit means present-and-false is never implied: the key exists even when defaulted.
        assert!(
            args.get("headless").is_some(),
            "the field may never be omitted, or the default would live in Squire and not in Jack"
        );
    }

    // The other side of the same seam: the fallback really does ask for a window, so a broken
    // `Visibility::headless` mapping cannot silently make the retry headless too.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_visible_session_is_created_headed() {
        let args = create_session_args(None, None, None, Visibility::Visible);
        assert_eq!(
            args["headless"], false,
            "the fallback browser is a real window"
        );
        assert_eq!(
            args["platform"], "web",
            "the platform is the same on both paths"
        );
    }

    // --- #834: the visible fallback, its single trigger and its single notice -------------------

    // The decision itself, PURE: no browser, no host, no live server. The trigger must be the
    // check's own refusal and nothing else — a check that PASSED must never open a window, which is
    // exactly the speculative launch #834 forbids. And the fallback is spent once: already visible
    // plus another refusal must come back `Stay` so the caller reports instead of reopening, which
    // is what stops a persistently detectable browser from looping.
    #[test]
    fn a_visible_browser_is_earned_only_by_a_headless_refusal_and_only_once() {
        assert_eq!(
            after_headless_check(Some("navigator.webdriver is true"), false),
            AfterCheck::GoVisible,
            "a real refusal from the headless browser is the one and only trigger"
        );
        assert_eq!(
            after_headless_check(None, false),
            AfterCheck::Stay,
            "the check passed, so the headless browser stays: no window is opened for nothing"
        );
        assert_eq!(
            after_headless_check(Some("still HeadlessChrome"), true),
            AfterCheck::Stay,
            "already visible and refused again: report it, never reopen — this is the anti-loop"
        );
        assert_eq!(
            after_headless_check(None, true),
            AfterCheck::Stay,
            "the visible retry that passes simply carries on"
        );
    }

    // The notice, once. Two properties, both of which a per-engine implementation would break:
    // the wording says what is happening and why, and `take_notice` yields it exactly once.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_fallback_notice_names_the_visible_browser_and_fires_once() {
        let notice = fallback_notice();
        assert!(notice.contains("visible browser"), "{notice}");
        assert!(
            notice.contains("headless"),
            "the reason must be stated: {notice}"
        );
        assert!(
            !notice.contains('\n'),
            "it is one sentence for the operator, not a report: {notice}"
        );

        let host = SquireHost::with_endpoint("http://127.0.0.1:1");
        host.set_notice(notice.to_string());
        assert_eq!(
            host.take_notice().as_deref(),
            Some(notice),
            "first read sees it"
        );
        assert_eq!(
            host.take_notice(),
            None,
            "and the second read does not repeat it"
        );
    }

    // The whole loop through the seam, so the "exactly once" rule is proven and not just intended.
    // A per-engine or per-attempt notice is the bug this catches.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn the_fallback_opens_one_visible_browser_and_tells_the_operator_once() {
        let host = FakeHost::new(
            vec![
                Answer::Headless {
                    detail: "navigator.webdriver is true".into(),
                },
                Answer::Results(vec![Hit {
                    title: "t".into(),
                    url: "https://example.test/a".into(),
                    snippet: "s".into(),
                }]),
            ],
            Vec::new(),
        );
        let answer = search_with_visibility_fallback(host.as_ref(), Engine::Google, "q").await;
        assert!(
            matches!(answer, Answer::Results(_)),
            "the visible retry's result is returned, not the refusal: {answer:?}"
        );
        assert_eq!(
            host.went_visible(),
            1,
            "exactly one visible browser is opened"
        );
        assert_eq!(
            host.asked(),
            vec![Engine::Google, Engine::Google],
            "the retry is the same engine, searched twice"
        );
        assert_eq!(
            host.take_notice().as_deref(),
            Some(fallback_notice()),
            "the operator is told, in the one sentence, that a visible browser is opening"
        );
        assert!(
            host.take_notice().is_none(),
            "and is told EXACTLY once: a second read must find nothing"
        );
    }

    // A search whose check passed must look exactly as it did before #834: one attempt, no window,
    // no notice.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_passing_check_opens_no_window_and_says_nothing() {
        let host = FakeHost::new(
            vec![Answer::Results(vec![Hit {
                title: "t".into(),
                url: "https://example.test/a".into(),
                snippet: "s".into(),
            }])],
            Vec::new(),
        );
        let answer = search_with_visibility_fallback(host.as_ref(), Engine::Google, "q").await;
        assert!(matches!(answer, Answer::Results(_)), "{answer:?}");
        assert_eq!(host.went_visible(), 0, "nothing was opened speculatively");
        assert_eq!(host.asked(), vec![Engine::Google], "one attempt only");
        assert!(
            host.take_notice().is_none(),
            "so there is nothing to announce"
        );
    }

    // The anti-loop rule: if the visible browser ALSO fails the check, the refusal comes back as
    // the error after exactly one retry — never a third attempt, and never a second notice.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_second_refusal_ends_as_the_error_after_one_retry() {
        let host = FakeHost::new(
            vec![
                Answer::Headless {
                    detail: "navigator.webdriver is true".into(),
                },
                Answer::Headless {
                    detail: "HeadlessChrome in the agent".into(),
                },
            ],
            Vec::new(),
        );
        let answer = search_with_visibility_fallback(host.as_ref(), Engine::Google, "q").await;
        match answer {
            Answer::Headless { detail } => assert!(
                detail.contains("HeadlessChrome"),
                "the SECOND refusal is the one reported, so it is not a stale copy: {detail}"
            ),
            other => panic!("a second failure must surface as the refusal, got {other:?}"),
        }
        assert_eq!(
            host.went_visible(),
            1,
            "still only one visible browser was opened"
        );
        assert_eq!(host.asked().len(), 2, "two attempts, and no more");
    }

    // The seam above is blind to the tool's own `call`: the note is attached there, not in the
    // driver, so only driving `call` can see it. When the visible retry ALSO fails, the operator
    // must still be told a fallback happened — that is exactly the case where the sentence matters
    // most, and the case a notice attached only to `Outcome::Ok` could not reach.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_double_refusal_still_carries_the_fallback_notice_to_the_operator() {
        let host = FakeHost::new(
            vec![
                Answer::Headless {
                    detail: "navigator.webdriver is true".into(),
                },
                Answer::Headless {
                    detail: "HeadlessChrome in the agent".into(),
                },
            ],
            Vec::new(),
        );
        let tool = WebSearch::with_host(&DescriptionEnv::captured(), host.clone());
        match tool.call(json!({ "query": "rust release" }), &ctx()).await {
            Outcome::Error { message, .. } => {
                assert_eq!(
                    message.matches(fallback_notice()).count(),
                    1,
                    "the operator is told once that a visible browser was opened: {message}"
                );
                assert!(
                    message.starts_with(fallback_notice()),
                    "the sentence is prepended, never appended after the error body: {message}"
                );
                assert!(
                    message.contains("HeadlessChrome"),
                    "and the SECOND refusal detail is still reported, not lost to the note: \
                     {message}"
                );
            }
            other => {
                panic!("a double refusal is still the error, and it must carry the note: {other:?}")
            }
        }
        assert_eq!(host.went_visible(), 1, "one visible browser, no loop");
    }

    // `if (initialUrl)`, and the `navigate` tool performs no detection. Omitting it would leave the
    // typed `datadome_hard_block` error unreachable and make the engine fallback dead code.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_session_is_opened_at_the_page_the_engine_will_read() {
        let args = SquireHost::create_session_args_for(
            None,
            Some("https://example.test/search?q=x"),
            None,
            None,
            Visibility::Headless,
        );
        assert_eq!(
            args["url"], "https://example.test/search?q=x",
            "the initial url is what lets a DataDome block be detected"
        );
        let none =
            SquireHost::create_session_args_for(None, None, None, None, Visibility::Headless);
        assert!(
            none.get("url").is_none(),
            "no url means no url field, rather than an empty one"
        );
    }

    // Binary identity, pinned for the same reason as `headless`: with no explicit binary Squire
    // tries installed Chrome and falls back to bundled Chromium (Chrome for Testing), and that
    // fallback is invisible except for a log line — which is how #555's first measurements came to
    // be taken on the wrong browser. An explicit `executablePath` makes a missing browser an error
    // instead, and the tests below hold that seam in place.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_pinned_chrome_is_sent_as_an_explicit_executable_path() {
        let args = SquireHost::create_session_args_for(
            Some("/usr/bin/google-chrome-stable"),
            None,
            None,
            None,
            Visibility::Headless,
        );
        assert_eq!(
            args["executablePath"], "/usr/bin/google-chrome-stable",
            "a pinned binary must be an explicit executablePath, never a silent fallback"
        );
        assert_eq!(
            args["headless"], true,
            "pinning must not disturb the default visibility"
        );
        assert_eq!(
            args["platform"], "web",
            "pinning must not disturb the platform"
        );
    }

    #[cfg(feature = "webfetch")]
    #[test]
    fn an_absent_chrome_pins_nothing() {
        let args =
            SquireHost::create_session_args_for(None, None, None, None, Visibility::Headless);
        assert!(
            args.get("executablePath").is_none(),
            "with no override nothing is pinned: WebSearch must work on a host with no Chrome"
        );
        assert_eq!(args["headless"], true, "the visibility default still holds");
    }

    #[cfg(feature = "webfetch")]
    #[test]
    fn a_blank_chrome_override_is_treated_as_absent() {
        // An empty export is a common way to "unset" in a shell script; if it became the path "",
        // every session would die on launch instead of searching.
        assert_eq!(
            chrome_override_from(Some("   ".to_owned())),
            None,
            "a whitespace-only variable must not become an executable path"
        );
        assert_eq!(chrome_override_from(Some(String::new())), None);
        assert_eq!(
            chrome_override_from(None),
            None,
            "an unset variable pins nothing"
        );
        assert_eq!(
            chrome_override_from(Some(" /usr/bin/google-chrome \n".to_owned())).as_deref(),
            Some("/usr/bin/google-chrome"),
            "a real path is trimmed, not discarded"
        );
    }

    // The persistent profile, pinned for the same reason as `headless` and `executablePath`: it is
    // ONE key in a JSON object built by hand, so a dropped or renamed field means every session
    // starts from a blank profile — logins, consent cookies and captcha trust all evaporate, and
    // the symptom is "sites are flaky", not "a field is missing". Nothing else can see the key
    // without a live server.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_persistent_profile_is_passed_as_a_user_data_dir() {
        let profile = std::path::Path::new("/home/u/.jack/browser-profile");
        let args = SquireHost::create_session_args_for(
            None,
            None,
            Some(profile),
            None,
            Visibility::Headless,
        );
        assert_eq!(
            args["userDataDir"], "/home/u/.jack/browser-profile",
            "the profile must travel as `userDataDir`, the name Squire's schema declares"
        );
        let none =
            SquireHost::create_session_args_for(None, None, None, None, Visibility::Headless);
        assert!(
            none.get("userDataDir").is_none(),
            "no profile means no key, rather than an empty path Squire would treat as one"
        );
    }

    // **The #777 regression:** an attach must travel as `cdpEndpoint`, and it must be the ONLY way
    // the browser is reached — a `cdpEndpoint` next to a `userDataDir` is a launch that is not
    // happening, so Squire would take the profile lock again and the second search would die on
    // `ProcessSingleton`. The pair is asserted together because either half alone still collides.
    #[cfg(feature = "webfetch")]
    #[test]
    fn an_attach_is_sent_as_a_cdp_endpoint_and_replaces_the_launch() {
        let profile = std::path::Path::new("/home/u/.jack/browser-profile");
        let args = SquireHost::create_session_args_for(
            None,
            Some("https://example.test/s?q=x"),
            Some(profile),
            Some("http://127.0.0.1:9222"),
            Visibility::Headless,
        );
        assert_eq!(
            args["cdpEndpoint"], "http://127.0.0.1:9222",
            "every call after the first must ATTACH: a launch takes the profile lock and the \
             second stateless search dies on ProcessSingleton (#777)"
        );
        assert!(
            args.get("userDataDir").is_none(),
            "attaching must not also send userDataDir: the launch that owns the profile already \
             named it, and Squire ignores it on the attach path"
        );
        assert_eq!(
            args["url"], "https://example.test/s?q=x",
            "the url still travels on the attach path — it is what makes Squire's DataDome check \
             run (create-session.js:690 is inside `if (initialUrl)`), so a block still registers"
        );
        assert_eq!(
            args["headless"], true,
            "#834: attaching must not disturb the headless default either"
        );
    }

    // Without an attach the launch arguments are unchanged, so a first search still creates the
    // browser rather than silently sending an empty endpoint Squire could not dial.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_first_search_still_launches_when_there_is_nothing_to_attach_to() {
        let profile = std::path::Path::new("/home/u/.jack/browser-profile");
        let args = SquireHost::create_session_args_for(
            None,
            None,
            Some(profile),
            None,
            Visibility::Headless,
        );
        assert!(
            args.get("cdpEndpoint").is_none(),
            "with no browser yet there is nothing to attach to, so no endpoint is sent"
        );
        assert_eq!(
            args["userDataDir"], "/home/u/.jack/browser-profile",
            "the launch still names the profile, which is what the attach then shares"
        );
    }

    // **#777 part A: ownership must not hinge on whether an endpoint is configured.** The live
    // shape is a *loopback* server, whose Chrome runs on this very machine — so gating the attach
    // on `endpoint.is_none()` made the server launch the browser, gave Jack no handle to it, and
    // left it running to collide with the next search on `ProcessSingleton`. A loopback endpoint
    // therefore has to behave exactly like no endpoint.
    #[cfg(feature = "webfetch")]
    #[test]
    fn an_endpoint_does_not_take_the_browser_away_from_jack() {
        let profile = std::path::Path::new("/home/u/.jack/browser-profile");
        let args = SquireHost::create_session_args_for(
            None,
            Some("https://example.test/s?q=x"),
            Some(profile),
            Some("http://127.0.0.1:9222"),
            Visibility::Headless,
        );
        assert_eq!(
            args["cdpEndpoint"], "http://127.0.0.1:9222",
            "with a loopback endpoint configured the call must still attach to Jack's own browser"
        );
        assert!(
            args.get("userDataDir").is_none(),
            "attaching names no profile: the browser that took the lock already did"
        );
        assert!(!profile.as_os_str().is_empty());
    }

    // The helper is pure, so the rule is pinned even on a default build: `create_session_args_for`
    // and the session path are `webfetch`-only, but the ownership verdict is what they hang on.
    #[test]
    fn ownership_follows_the_address_and_not_the_presence_of_an_endpoint() {
        assert!(
            browser_is_jacks(None),
            "no endpoint ⇒ the bundled browser, which is Jack's"
        );
        for local in [
            "http://127.0.0.1:18400",
            "http://localhost:18400",
            "http://[::1]:18400/sse",
            // The host is compared against lowercase literals while an env var is whatever the
            // operator typed. `host_of` lowercases, so case is not the verdict's business — and
            // this pins that, because a verdict that flipped on `LOCALHOST` would detach from
            // Jack's own browser and fall back to the server-launch behaviour.
            "http://LOCALHOST:18400",
            "http://sub.LOCALHOST:18400",
        ] {
            assert!(browser_is_jacks(Some(local)), "{local} is this machine");
        }
        for remote in ["http://build-host:18400", "https://squire.example.test/sse"] {
            assert!(
                !browser_is_jacks(Some(remote)),
                "{remote} is another machine"
            );
        }
    }

    // The deliberate exception. `cdpEndpoint` is dialled by the server *from its own side*, so a
    // browser Jack launched here on `127.0.0.1` is simply the wrong machine for a remote host.
    #[test]
    fn a_remote_endpoint_leaves_the_browser_to_the_server() {
        for remote in [
            "http://build-host:18400",
            "https://squire.example.test/sse",
            "http://192.168.1.9:18400",
            // A bare hostname is *assumed* remote: it may resolve elsewhere by search domain, and a
            // wrong attach fails the search while a wrong detach only falls back to a server launch.
            "http://squire:18400",
        ] {
            assert!(
                !browser_is_jacks(Some(remote)),
                "{remote} runs its browser elsewhere, so an endpoint here would name the wrong host"
            );
        }
    }

    // **Reaping at session end, not only on the 120s idle.** The idle sweep only closes a browser
    // nobody searched on for two minutes; a session that did one search and went quiet would keep
    // the window (and the profile lock) until the process happened to outlive it.
    //
    // **Why the clones.** Both slots are `Arc`s, so keeping a clone alive after the host is gone
    // outlives an ordinary field drop — which is what makes this a discriminator rather than a
    // tautology. The `Weak` keeps no strong reference, so it dies exactly when the last handle does.
    #[cfg(feature = "webfetch")]
    #[test]
    fn a_dropped_host_releases_its_browser_at_session_end() {
        let host = SquireHost::from_env();
        let browser = Arc::new(Mutex::new(crate::websearch_browser::Browser::new(
            crate::websearch_browser::Inner::Theirs { port: 9222 },
        )));
        let watch = Arc::downgrade(&browser);
        *host.browser.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::clone(&browser));
        *host.session.lock().unwrap_or_else(|e| e.into_inner()) = Some("pw-1".to_string());
        drop(browser);

        // Outlive the host, so an ordinary field drop is not enough to satisfy the assertions.
        let slot = Arc::clone(&host.browser);
        let session = Arc::clone(&host.session);
        assert!(watch.upgrade().is_some(), "the host holds the browser");

        drop(host);

        assert!(
            slot.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
            "the host must empty its browser slot when the session ends"
        );
        assert!(
            session.lock().unwrap_or_else(|e| e.into_inner()).is_none(),
            "a session id belongs to the browser it was created in, so it goes with it"
        );
        assert!(
            watch.upgrade().is_none(),
            "the host must let go of its browser at session end: dropping the last handle is what \
             runs the teardown that kills the child and its private display (#777)"
        );
    }

    // directory would mix Jack's cookies and history into their real browsing. This asserts the
    // resolved path, not merely that some path came back — a "persistent profile" pointed at the
    // wrong home is worse than none, because it looks like it worked.
    #[test]
    fn the_profile_lives_under_jacks_state_and_never_a_browser_profile() {
        let under_config = browser_profile_dir(Some("/srv/jack-cfg".to_owned()), None)
            .expect("an explicit config dir always resolves");
        assert_eq!(
            under_config,
            std::path::PathBuf::from("/srv/jack-cfg/browser-profile"),
            "an explicit JACK_CONFIG_DIR is Jack's home, so the profile sits directly under it"
        );

        let under_home = browser_profile_dir(None, Some(std::path::PathBuf::from("/home/u")))
            .expect("a home always resolves");
        assert_eq!(
            under_home,
            std::path::PathBuf::from("/home/u/.jack/browser-profile"),
            "with no config override the profile is under Jack's own `.jack` home"
        );

        for profile in [&under_config, &under_home] {
            let text = profile.to_string_lossy();
            for forbidden in [
                "google-chrome",
                "chromium",
                "Library/Application Support",
                "Mozilla",
            ] {
                assert!(
                    !text.contains(forbidden),
                    "the profile must never name a real browser's directory ({forbidden}): {text}"
                );
            }
        }
    }

    // The no-guessing rule. With neither input there is no Jack home, and a fabricated path would
    // be written somewhere nobody looks while reading as persistence that works.
    #[test]
    fn no_config_home_means_no_profile_path_rather_than_a_guess() {
        assert_eq!(
            browser_profile_dir(None, None),
            None,
            "no config dir and no home means no profile, never a relative or temp path"
        );
        assert_eq!(
            browser_profile_dir(Some("   ".to_owned()), None),
            None,
            "a whitespace-only config dir is absent, the same rule the chrome override follows"
        );
    }

    // The reply line that makes a fallback visible. Both shapes are real: 1.34.12 appends the
    // binary, and older builds print the engine alone.
    #[test]
    fn the_launched_binary_is_read_from_the_session_reply() {
        assert_eq!(
            SquireHost::launched_binary(
                "WEB session created successfully with ID: abc\nPlatform: Web (Playwright)\n\
                 Browser: chromium — bundled Chromium (Chrome for Testing) — fallback\nHeadless: false"
            )
            .as_deref(),
            Some("chromium — bundled Chromium (Chrome for Testing) — fallback"),
            "a Chrome-for-Testing fallback must be readable from the reply"
        );
        assert_eq!(
            SquireHost::launched_binary("Platform: Web\nBrowser: chromium\nHeadless: false")
                .as_deref(),
            Some("chromium"),
            "a pre-1.34.12 reply names only the engine, and that is not an error"
        );
        assert_eq!(
            SquireHost::launched_binary("WEB session created with ID: abc"),
            None,
            "a reply with no Browser line reports nothing rather than guessing"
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

    // The `Err` arm of the check has its own wording, and it is the operator-facing text on the
    // double-failure path: a probe that could not be taken refuses, the visible retry refuses too,
    // and this sentence is what the operator reads. It must not still claim the browser is headed
    // by default (#834 made it headless-first), and it must keep the "will not send a search it
    // cannot vouch for" clause and the status.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_check_that_cannot_be_taken_says_headless_first_and_still_refuses() {
        // Nothing listens on port 1, so `evaluate` fails at the transport and the `Err` arm runs.
        let host = SquireHost::with_endpoint("http://127.0.0.1:1");
        let client = reqwest::Client::new();
        let detail = host
            .check_headless(&client, "sess-x")
            .await
            .expect("a check that could not be taken is a refusal, never a pass");
        assert!(
            detail.contains("headless browser first"),
            "it names the new headless-first order: {detail}"
        );
        assert!(
            detail.contains("retries it visible"),
            "and the visible retry: {detail}"
        );
        assert!(
            !detail.contains("runs a real headed browser behind a private display"),
            "the old headed-by-default claim must be gone: {detail}"
        );
        assert!(
            detail.contains("will not send a search it cannot vouch for"),
            "the refusal clause survives: {detail}"
        );
        assert!(
            detail.contains("never spoofs"),
            "so does the no-spoof rule: {detail}"
        );
    }

    // A DataDome hard block is an engine-level block, not a broken browser. Squire 1.34.13 throws
    // it as a typed error before the session returns (`create-session.js:737`); reading it as
    // "could not reach its browser server" would abort the whole search when a *different* engine
    // may not sit behind the same reputation wall.
    #[test]
    fn a_datadome_hard_block_is_an_engine_block_not_a_broken_browser() {
        let typed = "datadome_hard_block: DataDome refused https://site.test/ (captcha). The \
                     patchright retry is disabled. This is IP/ASN reputation, not fingerprint; use \
                     a different egress or a warmed persistent profile.";
        assert_eq!(
            session_failure(typed.to_string()),
            Answer::Blocked(Block::HardBlock),
            "a typed DataDome block puts the attempt in §4's fallback ordering"
        );
        // The prefix is matched, not the whole sentence: the tail varies by why-branch.
        assert_eq!(
            session_failure("  datadome_hard_block: whatever follows".to_string()),
            Answer::Blocked(Block::HardBlock),
            "leading whitespace and a different tail must still classify"
        );
        // Every other session failure stays a transport fault and aborts, because there is no
        // engine that would answer differently.
        for other in [
            "connection refused",
            "no session id here",
            "datadome", // not the typed prefix
            "",
        ] {
            assert!(
                matches!(
                    session_failure(other.to_string()),
                    Answer::Unreachable { .. }
                ),
                "`{other}` is not a typed block, so it must not be read as one"
            );
        }
    }

    // The Chrome-for-Testing marker is asserted rather than logged, because a wrong browser
    // produces wrong results without failing: #555's first measurements were taken on CfT precisely
    // because that fallback was only a log line.
    #[test]
    fn the_chrome_for_testing_fallback_is_recognised_from_the_browser_line() {
        assert!(is_chrome_for_testing(
            "chromium — bundled Chromium (Chrome for Testing) — fallback"
        ));
        assert!(
            is_chrome_for_testing("chromium — chrome for testing — fallback"),
            "matched case-insensitively, because it arrives as prose rather than a field"
        );
        for real in [
            "chromium — Google Chrome stable (channel chrome)",
            "chromium — custom executable /usr/bin/google-chrome-stable",
            "chromium — system Chromium /usr/bin/chromium",
            "chromium",
        ] {
            assert!(
                !is_chrome_for_testing(real),
                "`{real}` is a real browser and must not be refused"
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

    // --- #907 follow-up: the page must be PROVEN to be the one the query asked for ------------
    //
    // Measured live: a query reached Squire intact and the previous search's OWASP page stayed in
    // front, so the model got a well-formed result list for the wrong question. `navigate`'s reply
    // is untrusted (#559 note 28972 item 2), so a navigate that does nothing is invisible unless
    // the page is asked where it actually is. These tests run a fake MCP server and no browser.

    /// What a fake Squire does with a `playwright_navigate`.
    #[cfg(feature = "webfetch")]
    #[derive(Clone, Copy)]
    enum NavPolicy {
        /// Every navigate moves the page — the ordinary, working server.
        Obey,
        /// The first `n` navigates move the page, later ones are accepted and do nothing — the
        /// measured stale-page bug. A fresh `create_session(url)` still opens at its URL.
        IgnoreAfter(usize),
        /// No navigate ever moves the page, not even a fresh session — nothing can be landed on.
        NeverMove,
    }

    /// A fake Squire transport that ECHOES what it is sent and keeps a current page.
    ///
    /// The page is the whole point: `playwright_evaluate` answers the probe with the page it is
    /// really on and the extraction with hits named after that page, so a host that reads the
    /// wrong page returns the wrong hits in a form that looks perfectly valid.
    #[cfg(feature = "webfetch")]
    fn fake_browser_server(
        policy: NavPolicy,
    ) -> (
        String,
        std::sync::Arc<Mutex<Vec<Value>>>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let calls = std::sync::Arc::new(Mutex::new(Vec::<Value>::new()));
        let seen = std::sync::Arc::clone(&calls);
        let navigates = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&navigates);
        std::thread::spawn(move || {
            let page = std::sync::Arc::new(Mutex::new(String::new()));
            let created = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                // #907: one thread per CONNECTION. A single-threaded accept loop serialises every
                // RPC, and the client sends several per search, so each was waiting on the one
                // before it. With the client's own 60 s budget over the whole call, a slow reply
                // here read as "the browser server did not answer" rather than as a slow server.
                let page = std::sync::Arc::clone(&page);
                let seen = std::sync::Arc::clone(&seen);
                let counter = std::sync::Arc::clone(&counter);
                let created = std::sync::Arc::clone(&created);
                std::thread::spawn(move || {
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let mut len = 0usize;
                    let mut session = None;
                    loop {
                        let mut line = String::new();
                        if reader.read_line(&mut line).unwrap_or(0) == 0 {
                            break;
                        }
                        let line = line.trim_end();
                        let (name, value) = match line.split_once(':') {
                            Some((name, value)) => (name.to_ascii_lowercase(), value.trim()),
                            None => (String::new(), ""),
                        };
                        if name == "mcp-session-id" {
                            session = Some(value.to_string());
                        }
                        if name == "content-length" {
                            len = value.parse().unwrap_or(0);
                        }
                        if line.is_empty() {
                            break;
                        }
                    }
                    let mut body = vec![0u8; len];
                    use std::io::Read;
                    // `return`, not `continue`: this handler is a closure, not a loop, and it answers
                    // exactly one request per connection before dropping the socket.
                    if reader.read_exact(&mut body).is_err() {
                        return;
                    }
                    let body = String::from_utf8_lossy(&body).to_string();
                    let frame: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
                    let tool = frame
                        .get("params")
                        .and_then(|p| p.get("name"))
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let reply = if body.contains("\"initialize\"") {
                        let payload = json!({"jsonrpc":"2.0","id":1,"result":{}}).to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\nMcp-Session-Id: sess-1\r\ncontent-type: \
                         application/json\r\ncontent-length: {}\r\n\r\n{payload}",
                            payload.len()
                        )
                    } else if body.contains("notifications/initialized") {
                        "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\n\r\n".to_string()
                    } else if session.as_deref() != Some("sess-1") {
                        let payload = json!({"jsonrpc":"2.0","id":1,
                        "error":{"code":-32000,"message":"Bad Request: No valid session ID provided"}})
                    .to_string();
                        format!(
                            "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\n\
                         content-length: {}\r\n\r\n{payload}",
                            payload.len()
                        )
                    } else {
                        // Keep what was ASKED, so the test can decode the query back off the wire.
                        seen.lock()
                            .unwrap()
                            .push(json!({"tool": tool, "arguments": frame.get("params")
                            .and_then(|p| p.get("arguments")).cloned() }));
                        let args = frame
                            .get("params")
                            .and_then(|p| p.get("arguments"))
                            .cloned()
                            .unwrap_or(Value::Null);
                        let text = match tool.as_str() {
                            "create_session" => {
                                let created =
                                    created.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                                let requested = args
                                    .get("url")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let mut page = page.lock().unwrap();
                                match policy {
                                    NavPolicy::NeverMove => {}
                                    _ if requested.is_empty() => {}
                                    _ => *page = requested,
                                }
                                // A real browser, never Chrome for Testing, or the host refuses it.
                                format!(
                                    "WEB session created successfully with ID: sess-re{created}\n\
                                 Browser: chromium — Google Chrome stable (channel chrome)"
                                )
                            }
                            "playwright_navigate" => {
                                let requested = args
                                    .get("url")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let previous = counter.load(std::sync::atomic::Ordering::SeqCst);
                                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                                let obey = match policy {
                                    NavPolicy::Obey => true,
                                    NavPolicy::IgnoreAfter(n) => previous < n,
                                    NavPolicy::NeverMove => false,
                                };
                                if obey {
                                    *page.lock().unwrap() = requested;
                                }
                                "Navigated successfully".to_string()
                            }
                            "playwright_evaluate" => {
                                let script = args
                                    .get("script")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string();
                                let here = page.lock().unwrap().clone();
                                let query = here
                                    .split("q=")
                                    .nth(1)
                                    .map(|rest| rest.split('&').next().unwrap_or("").to_string())
                                    .unwrap_or_default();
                                if script.contains("location.href") {
                                    format!(
                                        "Script executed successfully. Result: {}",
                                        json!({"url": here, "title": format!("{query} — Search"),
                                           "text": format!("results for {query}")})
                                    )
                                } else if script.contains("a h3") {
                                    format!(
                                        "Script executed successfully. Result: {}",
                                        json!([{"title": format!("{query} page"),
                                            "href": format!("https://{query}.example/hit"),
                                            "dataHref": "", "cite": ""}])
                                    )
                                } else {
                                    // The headless check: a clean headed Chrome behind Xvfb.
                                    let ua = "Mozilla/5.0 (X11; Linux x86_64) Chrome/131.0.0.0";
                                    format!(
                                        "Script executed successfully. Result: {}",
                                        json!({"webdriver": false, "userAgent": ua, "plugins": 5,
                                           "languages": 2, "outerWidth": 1920,
                                           "outerHeight": 1080})
                                    )
                                }
                            }
                            other => format!("unknown tool {other}"),
                        };
                        let payload = json!({"jsonrpc":"2.0","id":1,"result":{"content":[
                        {"type":"text","text":text}]}})
                        .to_string();
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: \
                         {}\r\n\r\n{payload}",
                            payload.len()
                        )
                    };
                    // #907: these mocks answer ONE request per connection and then drop the socket,
                    // but reqwest pools the socket and will reuse it for the next RPC. A reused
                    // connection that the mock has already let go of is what made `search` report
                    // "the browser server did not answer" at random. Saying so in the reply keeps
                    // the two ends agreed: no reuse, one fresh accept per request, every time.
                    let reply = close_connection(reply);
                    stream.write_all(reply.as_bytes()).ok();
                });
            }
        });
        (format!("http://127.0.0.1:{port}/sse"), calls, navigates)
    }

    /// Declare the connection single-use, so the client does not pool it.
    ///
    /// The reply strings above carry no `Connection` header. Without one an HTTP/1.1 client may
    /// keep the socket and send its next request on it, but every mock here closes after replying —
    /// so the reuse lands on a dead socket. Gated with the three mocks that call it, all of which
    /// are `webfetch`-only, so `clippy -D warnings` is clean on both sides of the feature.
    #[cfg(feature = "webfetch")]
    fn close_connection(reply: String) -> String {
        reply.replacen("\r\n\r\n", "\r\nConnection: close\r\n\r\n", 1)
    }

    /// The header goes into the HEADER terminator, not into the body, and only the first time.
    ///
    /// The three mock tests drive this only through a whole live RPC, so a mock that silently
    /// stopped calling it — or a body that happened to contain `\r\n\r\n` — would still look
    /// green. This pins the string the reply has to carry: the split must be the header/body
    /// boundary, and a body carrying its own blank line must not have it rewritten.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_single_use_header_lands_in_the_header_terminator_only() {
        let reply = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\r\n{\"a\":1}";
        let closed = close_connection(reply.to_string());
        assert_eq!(
            closed,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nConnection: close\r\n\r\n{\"a\":1}",
            "the header must join the header block, leaving the body intact"
        );
        // Once per reply: a body of its own with a blank line keeps its shape.
        let body_with_break = "HTTP/1.1 200 OK\r\n\r\npre\r\n\r\npost";
        assert_eq!(
            close_connection(body_with_break.to_string()),
            "HTTP/1.1 200 OK\r\nConnection: close\r\n\r\npre\r\n\r\npost"
        );
        // A reply with no terminator at all is handed back unchanged rather than mangled.
        assert_eq!(
            close_connection("HTTP/1.1 200 OK".to_string()),
            "HTTP/1.1 200 OK"
        );
    }

    /// SERVE the endpoint and FETCH from it, then read the reply off the socket.
    ///
    /// The row above pins the function in isolation and the RPC rows go through the tool, but
    /// neither looks at the bytes on the wire — so a mock that served one of its other reply
    /// strings without `close_connection` would leave every one of them green while the pooling
    /// bug came back. This opens the socket by hand and asserts the served header directly.
    #[cfg(feature = "webfetch")]
    #[test]
    fn the_server_actually_serves_the_single_use_header() {
        use std::io::{BufRead, BufReader, Write};
        let (endpoint, _, _) = fake_browser_server(NavPolicy::Obey);
        let authority = endpoint
            .trim_start_matches("http://")
            .trim_end_matches("/sse");
        let mut stream = std::net::TcpStream::connect(authority).expect("connect to the mock");
        // An `initialize` body, so the mock takes its 200 branch rather than the no-session 400.
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#;
        write!(
            stream,
            "POST /sse HTTP/1.1\r\nhost: {authority}\r\ncontent-type: application/json\r\n\
             content-length: {}\r\n\r\n{body}",
            body.len()
        )
        .expect("write the request");
        stream.flush().ok();

        let mut reader = BufReader::new(stream);
        let mut head = String::new();
        // Read the header block exactly, stopping at the blank line: asserting on the whole
        // stream would also match a `Connection: close` that leaked into the body.
        loop {
            let mut line = String::new();
            assert!(
                reader.read_line(&mut line).unwrap_or(0) > 0,
                "socket closed early"
            );
            if line.trim_end().is_empty() {
                break;
            }
            head.push_str(&line);
        }
        assert!(
            head.contains("Connection: close"),
            "the served reply must declare the connection single-use, headers were: {head:?}"
        );
        assert!(
            head.starts_with("HTTP/1.1 200"),
            "the 200 branch was served: {head:?}"
        );
    }

    /// The `q=` each page-opening call actually carried, decoded back to text.    ///
    /// Both tools count: the FIRST search lands on the session it just created — `create_session`
    /// is passed the url and no navigate follows — while a later search has to navigate. Reading
    /// only navigates would therefore lose the first query entirely.
    #[cfg(feature = "webfetch")]
    fn sent_queries(calls: &Mutex<Vec<Value>>) -> Vec<String> {
        calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| {
                call["tool"] == "playwright_navigate" || call["tool"] == "create_session"
            })
            .filter_map(|call| call["arguments"]["url"].as_str())
            .filter_map(|url| url.split("q=").nth(1))
            .map(|query| percent_decode(query.split('&').next().unwrap_or_default()))
            .collect()
    }

    /// The model-facing text of a completed search.
    #[cfg(feature = "webfetch")]
    fn results_text(outcome: &Outcome) -> String {
        match outcome {
            Outcome::Ok { content, .. } => content.clone(),
            other => panic!("expected results, got {other:?}"),
        }
    }

    // (1) The wire half: two queries in one session must arrive AS SENT and answer differently.
    // The stale-page bug did not mangle the query, so this pins that it was never the encoding —
    // and would catch a mapping regression on the way back in.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn two_queries_in_one_session_reach_the_server_verbatim_and_differ() {
        // Characters that survive only through correct percent-encoding: space, `+`, `&`, `#`.
        let first = "Rust 2024 edition release date";
        let second = "cgroup v2 memory.max & io";
        let (endpoint, calls, _) = fake_browser_server(NavPolicy::Obey);
        let tool = WebSearch::with_host(
            &DescriptionEnv::captured(),
            Arc::new(SquireHost::with_endpoint(&endpoint)),
        );
        let one = results_text(&tool.call(json!({ "query": first }), &ctx()).await);
        let two = results_text(&tool.call(json!({ "query": second }), &ctx()).await);

        assert_eq!(
            sent_queries(&calls),
            vec![first.to_string(), second.to_string()],
            "both queries must reach the server exactly as the model wrote them"
        );
        assert!(
            one.contains("Rust%202024")
                || one.contains("Rust 2024")
                || one.contains("www.google.com"),
            "{one}"
        );
        assert!(one.contains("https://Rust"), "first page's hit: {one}");
        assert!(two.contains("https://cgroup"), "second page's hit: {two}");
        assert_ne!(one, two, "two different queries cannot give one result set");
    }

    // (2) The guard. The server accepts the first navigate and then does nothing, so without the
    // guard the second search reads the FIRST page — the measured symptom exactly. The host must
    // notice, re-navigate, and finally replace the session rather than return the wrong hits.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_navigate_that_does_nothing_still_reads_the_requested_page() {
        let first = "owasp top ten";
        let second = "rust 2024 edition";
        // The first search lands on its fresh session and never navigates, so the
        // second search's navigate is the FIRST one — ignore from there, or nothing is ignored.
        let (endpoint, calls, navigates) = fake_browser_server(NavPolicy::IgnoreAfter(0));
        let tool = WebSearch::with_host(
            &DescriptionEnv::captured(),
            Arc::new(SquireHost::with_endpoint(&endpoint)),
        );
        results_text(&tool.call(json!({ "query": first }), &ctx()).await);
        let out = tool.call(json!({ "query": second }), &ctx()).await;
        let two = results_text(&out);
        assert!(
            two.contains("rust"),
            "the second query's hits, not the first page's: {two}"
        );
        assert!(
            !two.contains("owasp"),
            "the first page's OWASP hits must not be returned for a Rust query: {two}"
        );
        assert!(
            navigates.load(std::sync::atomic::Ordering::SeqCst) >= 2,
            "it escalated: the accepted-but-ignored navigate was retried"
        );
        // The session was recreated rather than read as-is: a second create_session went out.
        assert_eq!(
            calls
                .lock()
                .unwrap()
                .iter()
                .filter(|call| call["tool"] == "create_session")
                .count(),
            2,
            "the third attempt replaces the session instead of trusting the page"
        );
    }

    // (3) When nothing can be landed on, the wrong page is refused rather than read, and the
    // failure text names both addresses — a mismatch is not an empty result list.
    #[cfg(feature = "webfetch")]
    #[tokio::test]
    async fn a_page_that_never_follows_is_refused_by_name() {
        let (endpoint, _, _) = fake_browser_server(NavPolicy::NeverMove);
        let tool = WebSearch::with_host(
            &DescriptionEnv::captured(),
            Arc::new(SquireHost::with_endpoint(&endpoint)),
        );
        match tool.call(json!({ "query": "rust 2024" }), &ctx()).await {
            Outcome::Error { message, .. } => {
                assert!(
                    message.contains("would not show the requested page"),
                    "{message}"
                );
                assert!(
                    message.contains("q=rust%202024") || message.contains("rust%202024"),
                    "names what was asked for: {message}"
                );
                assert!(!message.contains("No results"), "{message}");
            }
            other => panic!("a stale page must be refused, not read: {other:?}"),
        }
    }

    /// A search must survive Jack's own launch failing (F0).
    ///
    /// The live case is a `/snap/bin/chromium` that snap refuses to exec: owning the browser turned
    /// a working search into no search, when the server on the same machine would have launched its
    /// own browser exactly as it did before #777. So the failure falls back to the pre-change call
    /// and the search still succeeds.
    ///
    /// `JACK_CHROME` is process-global, so this holds [`policy_paths::test_support::lock`] — the
    /// crate's serial guard for environment edits — and restores the variable on the way out. The
    /// guard is a `std` lock held across the search's await on purpose: it keeps the env pinned for
    /// the whole search, and it only fences the few tests that edit the environment. The lock
    /// listeners (`wait_for_advertised`) are `std` too, so nothing needs an async-aware lock here.
    #[cfg(feature = "webfetch")]
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn a_search_survives_a_failed_launch_by_letting_the_server_launch() {
        let _serial = crate::policy_paths::test_support::lock();
        let _env = ChromeEnv::set("/definitely/not/here");

        let (endpoint, calls, _) = fake_browser_server(NavPolicy::Obey);
        let tool = WebSearch::with_host(
            &DescriptionEnv::captured(),
            Arc::new(SquireHost::with_endpoint(&endpoint)),
        );
        // The launch is impossible, so this only returns at all through the fallback.
        let text = results_text(&tool.call(json!({ "query": "rust 2024" }), &ctx()).await);
        assert!(
            text.contains("https://rust"),
            "the search read its page: {text}"
        );

        let calls = calls.lock().unwrap();
        let created = calls
            .iter()
            .find(|call| call["tool"] == "create_session")
            .expect("a session was still created");
        let arguments = &created["arguments"];
        assert!(
            arguments.get("userDataDir").is_none(),
            "nothing is owned on the fallback, so no profile is named: {arguments}"
        );
        assert!(
            arguments.get("cdpEndpoint").is_none(),
            "there is no browser to attach, so the server launches its own: {arguments}"
        );
    }

    /// `$JACK_CHROME` set for as long as this value lives, restored on `Drop` (panic included).
    #[cfg(feature = "webfetch")]
    struct ChromeEnv(Option<std::ffi::OsString>);

    #[cfg(feature = "webfetch")]
    impl ChromeEnv {
        fn set(binary: &str) -> Self {
            let previous = std::env::var_os(CHROME_ENV);
            std::env::set_var(CHROME_ENV, binary);
            Self(previous)
        }
    }

    #[cfg(feature = "webfetch")]
    impl Drop for ChromeEnv {
        fn drop(&mut self) {
            match self.0.take() {
                Some(value) => std::env::set_var(CHROME_ENV, value),
                None => std::env::remove_var(CHROME_ENV),
            }
        }
    }

    #[test]
    fn a_page_is_identified_by_its_host_and_query_not_its_rewritten_parameters() {
        // Same host and query, different path, scheme and extra parameters: the same page.
        assert!(is_the_requested_page(
            "https://www.google.com/search?q=rust+2024&udm=14",
            "https://www.google.com/search?hl=en&q=rust%202024&udm=14"
        ));
        // A stale page: the previous query's URL, on the same host.
        assert!(!is_the_requested_page(
            "https://www.google.com/search?q=rust&udm=14",
            "https://www.google.com/search?q=owasp%20top%20ten&udm=14"
        ));
        // A query that merely starts the same is not the same query.
        assert!(!is_the_requested_page(
            "https://www.google.com/search?q=rust",
            "https://www.google.com/search?q=rustic"
        ));
        // A captcha wall names no `q=` of its own but is still Google, so the solver can act on
        // it — refusing it here would report a captcha as a page that never arrived.
        assert!(is_the_requested_page(
            "https://www.google.com/search?q=rust",
            "https://www.google.com/sorry/index"
        ));
        // A redirect to another host (a consent wall) is not the requested page.
        assert!(!is_the_requested_page(
            "https://www.google.com/search?q=rust",
            "https://consent.google.com/m?q=rust"
        ));
        // A page carrying no `q=` at all cannot be vouched for.
        assert!(!is_the_requested_page(
            "https://www.google.com/search?q=rust",
            "about:blank"
        ));
    }
}
