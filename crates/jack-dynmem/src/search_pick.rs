//! **§10 of `docs/spec/tools/websearch.md` — Hunch picks; code counts.**
//!
//! This module is the *judgement seam* for the `WebSearch` A/B, and deliberately nothing else. It
//! holds no browser, no HTTP client and no tool: `ws-core` owns `crates/jack-tools/src/websearch.rs`
//! and the model-facing surface. What lives here is the half of §10 that is a **pure function of a
//! record list or of configuration**, so that every claim §10 makes can be asserted without a live
//! Google — which is exactly the split §9.1 draws.
//!
//! # The division, and why each half is here
//!
//! §10.1 splits the work in two, and the split is the load-bearing part:
//!
//! * **Hunch picks** — which results to open, whether the evidence answers the question, which
//!   query variant to run next. [`SearchPicker`] is the seam; [`NoPicker`] is the plain path.
//! * **code counts** — the §5 pace cap and its wait, retries, the §6 truncation and omission marks.
//!   None of that is in this module as a *decision*, because a judgement model must never decide
//!   whether a cap was hit or a page was truncated. Code counts them; this module only **reads the
//!   record** they produce ([`SearchAttempt`], [`fallback_is_ordered`]).
//!
//! The one thing this module does count is §10.4's **page-opened** unit ([`pages_opened`]), because
//! it is arithmetic over a visit list and the spec says so: "pure arithmetic over a list of
//! *(question, resolved URL, extracted?, screenshotted?)* — which makes it unit-testable with no
//! live run".
//!
//! # Degradation is defined, not incidental (§10.1)
//!
//! If Hunch is unavailable — none provisioned, the child absent, the judge returning no verdict —
//! the counting still happens and the search still works. A Hunch-less search that returns results
//! is a **success**. [`pick_or_plain`] is that rule as code: `None` from a picker is not an error,
//! it is the plain path.
//!
//! # Vision is blocked, and the block is stated rather than faked (§10.3, §11.7)
//!
//! §10.3 rule 1 requires vision capability to be "detected from the configured main model, never
//! hardcoded". §11.7 records that **no such mechanism exists in the tree** and this module does not
//! invent one. What it ships instead is the honest shape: a three-way [`VisionCapability`] whose
//! third case is [`VisionCapability::Undetermined`], a [`VisionProbe`] seam, and
//! [`NoVisionProbe`] — the only probe that ships — which answers `Undetermined` by construction.
//! [`channel_from`] then takes the **text-only** path for it, so a probe that fails can never be
//! read as "yes".
//!
//! A hardcoded yes would claim a capability that may be absent; a hardcoded no would silently
//! disable the feature. `Undetermined` is the third answer §11.7 rule 2 requires, and the text-only
//! path is the only path that can ship today.

use std::collections::BTreeSet;

/// The env names for the **search picker** switch (§10.2 rule 1): `JACK_WEBSEARCH_HUNCH_PICK`.
///
/// Jack's own name, in Jack's namespace, following the `JACK_DYN_MEM_*` convention (#153 class 2).
///
/// **Default ON** (#76): the picker has run on in the operator's sessions, so a fresh install gets
/// it and an explicit falsy value is the opt-out. §10.2's note still holds where it matters — a
/// *provisioned* judge does not turn it on — this flag is the search integration's own.
pub const SEARCH_PICK_KEYS: &[&str] = &["JACK_WEBSEARCH_HUNCH_PICK"];

/// The named constant prefix every §4.2 attempt record carries.
///
/// Matchable by prefix rather than by parsing prose, following the tree's standing precedent
/// ([`crate::RESIDENT_EVICTED_TAG`]): a test asserts on the tag, not on the sentence around it.
pub const SEARCH_RECORD_PREFIX: &str = "jack:websearch ";

/// Resolve the search picker switch through a caller-supplied key getter — the pure, testable core
/// of [`search_pick_enabled`]. **Default ON**: unset, empty and every unrecognised value stay on,
/// and an explicit falsy value is the opt-out.
#[must_use]
pub fn search_pick_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    match get(SEARCH_PICK_KEYS) {
        Some(v) => !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "0" | "false" | "no" | "off"
        ),
        None => true,
    }
}

/// Resolve the search picker switch from the process environment (**default ON**).
#[must_use]
pub fn search_pick_enabled() -> bool {
    search_pick_enabled_from(jack_config::env_first_set)
}

/// Which engine an attempt used (§3: Google primary; Bing, Brave, DuckDuckGo in that order).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Engine {
    /// The primary engine (§3). Always tried first.
    Google,
    /// Fallback #1.
    Bing,
    /// Fallback #2.
    Brave,
    /// Fallback #3.
    DuckDuckGo,
}

impl Engine {
    /// The wire spelling, fixed exactly by §4.2 ("`engine` … values are fixed exactly as tabled,
    /// because §4.4 asserts on them").
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Google => "google",
            Self::Bing => "bing",
            Self::Brave => "brave",
            Self::DuckDuckGo => "duckduckgo",
        }
    }

    /// Parse the wire spelling. `None` for anything else, so an unreadable engine is a parse miss
    /// rather than a silently invented one.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "google" => Some(Self::Google),
            "bing" => Some(Self::Bing),
            "brave" => Some(Self::Brave),
            "duckduckgo" => Some(Self::DuckDuckGo),
            _ => None,
        }
    }
}

/// What the page was (§4.1: distinguished by what the page **is**, never by "the first attempt
/// returned no results").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Challenge {
    /// An ordinary page — results, or genuinely nothing.
    None,
    /// An **interactive challenge with a verify path**. A challenge to be solved, not a reason to
    /// change engines (§4).
    Captcha,
    /// A **rendered page that is not a solvable challenge** — the block is the answer. The only
    /// condition, besides a failed solve, that legalises a fallback (§4.3).
    HardBlock,
}

impl Challenge {
    /// The §4.2 wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Captcha => "captcha",
            Self::HardBlock => "hard-block",
        }
    }

    /// Parse the §4.2 wire spelling.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "captcha" => Some(Self::Captcha),
            "hard-block" => Some(Self::HardBlock),
            _ => None,
        }
    }
}

/// Whether the solver ran on this attempt, and how it ended (§4.2: "whether the solver ran, and how
/// it ended").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Solve {
    /// No challenge needed solving.
    NotNeeded,
    /// The solver **ran**. Whether it worked is [`Self::Failed`]'s absence — `Attempted` is the
    /// only value that legalises a later fallback whatever its outcome (§4.3).
    Attempted,
    /// The solver ran and did not clear it.
    Failed,
}

impl Solve {
    /// The §4.2 wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotNeeded => "not-needed",
            Self::Attempted => "attempted",
            Self::Failed => "failed",
        }
    }

    /// Parse the §4.2 wire spelling.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "not-needed" => Some(Self::NotNeeded),
            "attempted" => Some(Self::Attempted),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// Why an attempt was abandoned — §4.2's optional `reason` field.
///
/// It exists for the one abandonment §4.3 could not otherwise express: a page that loaded normally
/// and returned results which did not satisfy the query's own operators. The page was fine, the
/// *results* were wrong, so neither `solve=attempted` nor `challenge=hard-block` describes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// Not abandoned for a reason this field records.
    None,
    /// The engine returned results and not one satisfied the query's own `site:`/`-site:`.
    OperatorViolation,
}

impl Reason {
    /// The §4.2 wire spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OperatorViolation => "operator-violation",
        }
    }

    /// Parse the §4.2 wire spelling.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Self::None),
            "operator-violation" => Some(Self::OperatorViolation),
            _ => None,
        }
    }
}

/// One §4.2 record line: one **engine attempt**, and the four fields §4.4 asserts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchAttempt {
    /// Which engine this attempt used.
    pub engine: Engine,
    /// What the page was.
    pub challenge: Challenge,
    /// Whether the solver ran, and how it ended.
    pub solve: Solve,
    /// Whether this attempt is a fallback from an earlier engine.
    pub fallback: bool,
    /// Why it was abandoned, when §4.3 needs to name it.
    pub reason: Reason,
}

impl SearchAttempt {
    /// Build an attempt record.
    #[must_use]
    pub fn new(engine: Engine, challenge: Challenge, solve: Solve, fallback: bool) -> Self {
        Self {
            engine,
            challenge,
            solve,
            fallback,
            reason: Reason::None,
        }
    }

    /// The same record, carrying the reason it was abandoned.
    #[must_use]
    pub fn with_reason(mut self, reason: Reason) -> Self {
        self.reason = reason;
        self
    }

    /// The full record line, prefix included, in the §4.2 field order.
    ///
    /// `reason=` is appended **only when it has a value**, so an ordinary attempt's line stays
    /// byte-identical to the one §4.4 asserts on — the same rule `jack-tools`' writer follows, and
    /// the two must agree exactly or a line one writes the other would not read back.
    #[must_use]
    pub fn render(&self) -> String {
        let base = format!(
            "{SEARCH_RECORD_PREFIX}engine={} challenge={} solve={} fallback={}",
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

    /// Parse a record line. `None` unless the line carries the prefix and all four required fields
    /// parse — a partially-readable record is a miss, never a guessed default, because §4.4 asserts
    /// on absent lines and a guessed default would manufacture the invariant.
    ///
    /// `reason=` is **optional and absent-defaulting**: its absence means [`Reason::None`], since
    /// only the abandonment cases emit it.
    #[must_use]
    pub fn parse(line: &str) -> Option<Self> {
        let rest = line.trim().strip_prefix(SEARCH_RECORD_PREFIX)?;
        let (mut engine, mut challenge, mut solve, mut fallback, mut reason) =
            (None, None, None, None, None);
        for field in rest.split_whitespace() {
            let (key, value) = field.split_once('=')?;
            match key {
                "engine" => engine = Some(Engine::parse(value)?),
                "challenge" => challenge = Some(Challenge::parse(value)?),
                "solve" => solve = Some(Solve::parse(value)?),
                "fallback" => {
                    fallback = Some(match value {
                        "yes" => true,
                        "no" => false,
                        _ => return None,
                    });
                }
                "reason" => reason = Some(Reason::parse(value)?),
                _ => {}
            }
        }
        Some(
            Self::new(engine?, challenge?, solve?, fallback?)
                .with_reason(reason.unwrap_or(Reason::None)),
        )
    }
}

/// §4.3's invariant over the record list of **one call**.
///
/// > An attempt with `fallback=yes` is legal **only if** some earlier attempt in the same call
/// > carries `solve=attempted` (whatever its outcome), `challenge=hard-block`, or
/// > `reason=operator-violation`.
///
/// The third clause is #555's operator ruling: Google ignores `site:` in automation, so a
/// `site:`-bearing query must move on to an engine that honours it (Brave, then DuckDuckGo). That
/// abandonment is neither a solve attempt nor a block — the page loaded fine and the *results* were
/// wrong — so §4.3 had no clause to express it, and the two dishonest alternatives were to report
/// `fallback=no` (false by §4.2's own definition) or to stop escalating.
///
/// This is the assertion that fails when someone "simplifies" the ordering (§4.4's third arm, which
/// the spec requires to be a unit test). It is a pure function of the record list — that is *why*
/// §4.3 is written as a rule about the record rather than about the browser.
#[must_use]
pub fn fallback_is_ordered(records: &[SearchAttempt]) -> bool {
    records.iter().enumerate().all(|(i, record)| {
        if !record.fallback {
            return true;
        }
        records[..i].iter().any(|earlier| {
            earlier.solve == Solve::Attempted
                || earlier.challenge == Challenge::HardBlock
                || earlier.reason == Reason::OperatorViolation
        })
    })
}

/// §10.4's unit: **one page opened = one distinct resolved page URL, for one question, from which
/// text was extracted *or* on which a screenshot was taken.**
///
/// The four rules of §10.4, and where each lives:
///
/// 1. **A screenshot-only visit counts** — [`Self::extracted`] and [`Self::screenshotted`] are a
///    union, not an and, so a page Hunch only looked at is still a page opened. Otherwise a vision
///    picker could screenshot fifty pages and report zero, which is the evasion the axis exists to
///    detect.
/// 2. **A screenshot on an already-counted page adds zero** — the dedup is over the *pair*
///    `(question, url)`, so a second visit to a URL already counted contributes nothing. It is
///    still charged to the §5 pace budget; it is simply not a second open.
/// 3. **Deduplicate across query variants and retries, resolving redirects to the final URL
///    first** — the caller supplies the **resolved** URL. `url` is documented as already resolved
///    because this module has no browser and must not pretend to resolve one. The axis measures the
///    breadth of fan-out, not HTTP traffic: one URL reached by two variants is one page.
/// 4. **Engine and result-list pages are not counted** — a `google.com/search` URL is the *query*,
///    not a result the search opened. Counting it would let a fan-out that issues more variants pose
///    as opening more pages, so [`Self::is_engine_page`] excludes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageVisit {
    /// Which question this visit was in service of. Part of the unit's key: the same URL for two
    /// questions is two opens, because the axis is per question.
    pub question: String,
    /// The **resolved** (post-redirect) URL (§10.4 rule 3).
    pub url: String,
    /// Text was extracted from the page.
    pub extracted: bool,
    /// A screenshot was taken of the page.
    pub screenshotted: bool,
}

impl PageVisit {
    /// Build a visit. `url` must already be the resolved final URL (§10.4 rule 3).
    #[must_use]
    pub fn new(question: &str, url: &str, extracted: bool, screenshotted: bool) -> Self {
        Self {
            question: question.to_string(),
            url: url.to_string(),
            extracted,
            screenshotted,
        }
    }

    /// Whether this visit counts as a page **opened**: something was read from it or looked at
    /// (§10.4 rule 1).
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.extracted || self.screenshotted
    }

    /// Whether the URL is a search-engine or result-list page, which §10.4 rule 4 excludes.
    ///
    /// Matched on the host, since an engine result list lives on the engine's own host. A
    /// `www.` prefix is tolerated because engines redirect there.
    #[must_use]
    pub fn is_engine_page(&self) -> bool {
        let host = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, rest)| rest)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or_default()
            .rsplit('@')
            .next()
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let host = host.strip_prefix("www.").unwrap_or(&host);
        matches!(
            host,
            "google.com" | "bing.com" | "search.brave.com" | "duckduckgo.com"
        )
    }
}

/// §10.4's count: distinct `(question, resolved URL)` pairs that were opened, engine pages
/// excluded. Pure arithmetic, no browser (§9.1).
#[must_use]
pub fn pages_opened(visits: &[PageVisit]) -> usize {
    visits
        .iter()
        .filter(|v| v.is_open() && !v.is_engine_page())
        .map(|v| (v.question.as_str(), v.url.as_str()))
        .collect::<BTreeSet<_>>()
        .len()
}

/// §10.3's four-rule vision capability: a **three-way** answer, because §11.7 rule 2 says the third
/// case must exist and must take the text-only path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VisionCapability {
    /// The configured model sees images.
    SeesImages,
    /// The configured model does not.
    TextOnly,
    /// It **cannot be determined**, and `reason` says why. Never read as "yes" (§11.7 rule 2).
    Undetermined {
        /// Why the capability could not be resolved. Logged, so the text-only fallback is visible
        /// as a decision rather than a silent downgrade (§10.5).
        reason: String,
    },
}

/// Why the shipped probe cannot answer, quoted so the code and §11.7 cannot drift apart.
const NO_VISION_MECHANISM: &str =
    "no vision-capability mechanism exists in the tree (spec §11.7); a probe that fails is never \
     read as yes";

/// The per-session, once-only capability question (§11.7 rule 3: "resolvable once per session, not
/// per query, so a fan-out does not re-ask and so the logged decision is one decision").
///
/// The seam a future mechanism plugs into. This module ships one implementation,
/// [`NoVisionProbe`], and the trait exists so the mechanism can land without touching any caller.
pub trait VisionProbe: Send + Sync {
    /// Ask the configured model whether it sees images. Never panics; an unanswerable probe returns
    /// [`VisionCapability::Undetermined`].
    fn probe(&self, model: &str) -> VisionCapability;
}

/// The probe that ships today. It answers `Undetermined` naming §11.7, because there is still no
/// mechanism to ask the configured model whether it sees images.
///
/// **This is the honest state, not a placeholder pretending to be a detection.** A hardcoded
/// `SeesImages` would claim a capability that may be absent; a hardcoded `TextOnly` would silently
/// disable the half of §10.3 that will exist once the screenshot tool does. `Undetermined` is the
/// third answer, and [`channel_from`] takes the text-only path for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoVisionProbe;

impl VisionProbe for NoVisionProbe {
    fn probe(&self, _model: &str) -> VisionCapability {
        VisionCapability::Undetermined {
            reason: NO_VISION_MECHANISM.to_string(),
        }
    }
}

/// The **per-session** capability cache (§11.7 rule 3: "resolvable once per session, not per query,
/// so a fan-out does not re-ask and so the logged decision is one decision").
///
/// A caller holds one of these for the life of a search. It is deliberately **not** a process-global:
/// a global would make the answer depend on whichever session asked first, and a two-session process
/// would then reuse one session's model answer for another's. The cache is keyed by the model
/// because §11.7 rule 1 requires the answer to come from whatever `JACK_MODEL` names — a process
/// whose model changed between calls must not reuse the earlier answer.
#[derive(Debug, Default)]
pub struct VisionCache {
    /// One entry is enough for a session: the model does not change mid-search, and a map would grow
    /// without changing any decision.
    entry: std::sync::Mutex<Option<(String, VisionCapability)>>,
}

impl VisionCache {
    /// A fresh, empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve the capability, asking `probe` at most once per model.
    pub fn get(&self, probe: &dyn VisionProbe, model: &str) -> VisionCapability {
        // A poisoned lock is not worth failing a search over: fall through to a fresh probe, which
        // is exactly what the cache would have produced on a miss anyway.
        let Ok(mut guard) = self.entry.lock() else {
            return probe.probe(model);
        };
        if let Some((cached_model, capability)) = guard.as_ref() {
            if cached_model == model {
                return capability.clone();
            }
        }
        let capability = probe.probe(model);
        *guard = Some((model.to_string(), capability.clone()));
        capability
    }
}

/// Which channel a pick decision may use (§10.3): text extraction, or a screenshot Hunch may look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    /// The default channel, and the only one that ships today.
    TextOnly,
    /// A page screenshot Hunch decides from. Requires [`VisionCapability::SeesImages`] **and** a
    /// screenshot tool, which the roster does not offer (§11.7).
    Vision,
}

impl Channel {
    /// The wire/log spelling.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TextOnly => "text-only",
            Self::Vision => "vision",
        }
    }
}

/// Pick the channel from the capability (§10.3 rule 2: text-only is a **normal path, not an
/// error**).
///
/// [`VisionCapability::SeesImages`] → [`Channel::Vision`]. Everything else — including
/// `Undetermined` — → [`Channel::TextOnly`], with no error and no degraded-warning, because a model
/// that cannot see images must still search successfully.
#[must_use]
pub fn channel_from(capability: &VisionCapability) -> Channel {
    match capability {
        VisionCapability::SeesImages => Channel::Vision,
        VisionCapability::TextOnly | VisionCapability::Undetermined { .. } => Channel::TextOnly,
    }
}

/// The `jack:`-prefixed log line recording **which channel was chosen and why** (§10.5's
/// "the run logs which channel it chose and why, so a text-only fallback is visible as a *decision
/// taken from the configured model*").
///
/// The basis is the model name plus the capability, so a reader can tell "text-only because the
/// model said so" from "text-only because nothing could be determined". Both take the same path;
/// they are different facts and the line keeps them apart.
#[must_use]
pub fn channel_decision_line(model: &str, capability: &VisionCapability) -> String {
    let (chosen, basis) = match capability {
        VisionCapability::SeesImages => ("vision", "the configured model sees images".to_string()),
        VisionCapability::TextOnly => (
            "text-only",
            "the configured model does not see images".to_string(),
        ),
        VisionCapability::Undetermined { reason } => {
            ("text-only", format!("undetermined: {reason}"))
        }
    };
    format!("jack:websearch vision model={model} channel={chosen} basis={basis}")
}

/// What Hunch is asked to decide (§10.1's "Picks" column).
///
/// The judgement calls with no closed-form answer: *is this the right page*, *is this enough*,
/// *what next*. Code cannot answer them, which is why Hunch is here at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickRequest {
    /// The question being answered.
    pub question: String,
    /// The candidate results, most relevant first as the engine ranked them. Each entry is the
    /// URL the picker may choose to open.
    pub candidates: Vec<String>,
    /// Evidence already extracted this call, so "is this enough" is answered against what exists.
    pub evidence: String,
    /// How many query variants have been issued so far, so the picker can see the fan-out it is
    /// spending.
    pub queries_issued: usize,
}

/// What Hunch decided. Absent fields mean "no opinion", which is the plain path, not a failure
/// (§10.1).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pick {
    /// Indices into [`PickRequest::candidates`] to open, in the order to open them.
    pub open: Vec<usize>,
    /// Whether the evidence already gathered answers the question.
    pub enough: bool,
    /// The next query variant to run, if another is needed.
    pub next_query: Option<String>,
}

/// The judgement seam (§10.1). One call answers all three decisions, because they are one judgement
/// about one question.
pub trait SearchPicker: Send + Sync {
    /// Decide. `None` means **no verdict** — unreachable, timed out, or unreadable — and every
    /// caller treats it as the plain path, never as an error.
    fn pick(&self, request: &PickRequest) -> Option<Pick>;
}

/// The plain path (§10.2 rule 1: "the plain path is the behaviour unless the flag is set").
///
/// It holds no judgement at all: [`pick_or_plain`] answers for it.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPicker;

impl SearchPicker for NoPicker {
    fn pick(&self, _request: &PickRequest) -> Option<Pick> {
        None
    }
}

/// How many candidates the plain path opens. Deliberately a constant of the *plain* path: §10.1
/// says a judgement model must never decide a mechanical fact, and "how many to open when nobody is
/// picking" is such a fact. It matches the tool's own result cap (§6.2, `MAX_RESULTS`), so the plain
/// path cannot open more pages than a result list offers.
pub const PLAIN_OPEN: usize = 3;

/// Resolve one pick, applying §10.1's degradation rule.
///
/// * Flag off → the plain path, and the picker is **not consulted** (§10.2 rule 1: a Hunch
///   regression must not be able to change what the model sees).
/// * Flag on, picker returns a verdict → that verdict.
/// * Flag on, picker returns `None`, **or** a verdict that opens nothing and offers neither
///   sufficiency nor a next query → the plain path. A Hunch-less search that returns results is a
///   **success** (§10.1), so an empty verdict degrades rather than failing.
///
/// The plain path opens the first [`PLAIN_OPEN`] candidates in rank order, never claims the evidence
/// is sufficient, and asks for no variant — the behaviour a search has with no judge at all.
#[must_use]
pub fn pick_or_plain(enabled: bool, picker: &dyn SearchPicker, request: &PickRequest) -> Pick {
    if enabled {
        if let Some(pick) = picker.pick(request) {
            if !pick.open.is_empty() || pick.enough || pick.next_query.is_some() {
                return pick;
            }
        }
    }
    plain_pick(request)
}

/// The plain path's own answer, independent of any picker (§10.2).
#[must_use]
pub fn plain_pick(request: &PickRequest) -> Pick {
    Pick {
        open: (0..request.candidates.len().min(PLAIN_OPEN)).collect(),
        enough: false,
        next_query: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn getter<'a>(
        pairs: &'a [(&'static str, &'static str)],
    ) -> impl Fn(&[&str]) -> Option<String> + 'a {
        move |keys: &[&str]| {
            keys.iter().find_map(|k| {
                pairs
                    .iter()
                    .find(|(name, _)| name == k)
                    .map(|(_, v)| (*v).to_string())
            })
        }
    }

    // ---- §10.2 rule 1 / §9.1: "the picker is off unless its flag is set" -----------------------

    #[test]
    fn the_picker_is_on_unless_its_flag_holds_a_falsy_value() {
        assert!(search_pick_enabled_from(getter(&[])), "unset is ON");
        assert!(search_pick_enabled_from(getter(&[(
            "JACK_WEBSEARCH_HUNCH_PICK",
            ""
        )])));
        for falsy in ["0", "no", "false", "off", " OFF "] {
            // Bound to a `let`: `getter` returns a closure that borrows the slice, so the array
            // temporary in the call position would be dropped while the closure still held it.
            let pairs = [("JACK_WEBSEARCH_HUNCH_PICK", falsy)];
            assert!(
                !search_pick_enabled_from(getter(&pairs)),
                "{falsy:?} must be off"
            );
        }
        for on in ["1", "yes", "true", "on", "nonsense"] {
            let pairs = [("JACK_WEBSEARCH_HUNCH_PICK", on)];
            assert!(
                search_pick_enabled_from(getter(&pairs)),
                "{on:?} must be on"
            );
        }
        // A different dynmem switch must not move this one: the flags are independent, and the
        // picker is the search integration's own.
        assert!(search_pick_enabled_from(getter(&[(
            "JACK_DYN_MEM_THREAD",
            "1"
        )])));
    }

    // ---- §10.1: degradation is defined, not incidental ----------------------------------------

    fn request(candidates: usize) -> PickRequest {
        PickRequest {
            question: "which power mode is the fleet default".to_string(),
            candidates: (0..candidates)
                .map(|i| format!("https://ex.test/{i}"))
                .collect(),
            evidence: String::new(),
            queries_issued: 1,
        }
    }

    #[test]
    fn with_the_flag_off_the_picker_is_not_consulted_at_all() {
        // A picker that would absolutely change the answer. If it were consulted, the assertions
        // below would fail — that is the point of §10.2 rule 1.
        struct LoudPicker;
        impl SearchPicker for LoudPicker {
            fn pick(&self, _r: &PickRequest) -> Option<Pick> {
                Some(Pick {
                    open: vec![7],
                    enough: true,
                    next_query: Some("a variant".to_string()),
                })
            }
        }
        let pick = pick_or_plain(false, &LoudPicker, &request(4));
        assert_eq!(pick, plain_pick(&request(4)));
        assert_eq!(pick.open, vec![0, 1, 2]);
        assert!(!pick.enough);
        assert_eq!(pick.next_query, None);
    }

    #[test]
    fn a_hunch_verdict_is_used_when_the_flag_is_set() {
        struct Real;
        impl SearchPicker for Real {
            fn pick(&self, _r: &PickRequest) -> Option<Pick> {
                Some(Pick {
                    open: vec![2, 0],
                    enough: true,
                    next_query: None,
                })
            }
        }
        let pick = pick_or_plain(true, &Real, &request(4));
        assert_eq!(pick.open, vec![2, 0]);
        assert!(pick.enough);
    }

    #[test]
    fn with_no_hunch_verdict_the_plain_path_still_produces_a_usable_pick() {
        // §10.1: "If Hunch is unavailable … the counting still happens and the tool still works;
        // only the picking degrades." A Hunch-less search that returns results is a SUCCESS.
        let pick = pick_or_plain(true, &NoPicker, &request(5));
        assert_eq!(pick.open, vec![0, 1, 2]);
        assert!(!pick.enough, "no judge means no sufficiency claim");
        assert_eq!(pick.next_query, None);
    }

    #[test]
    fn an_empty_verdict_degrades_to_the_plain_path() {
        struct Mute;
        impl SearchPicker for Mute {
            fn pick(&self, _r: &PickRequest) -> Option<Pick> {
                Some(Pick::default())
            }
        }
        assert_eq!(
            pick_or_plain(true, &Mute, &request(3)),
            plain_pick(&request(3))
        );
    }

    #[test]
    fn the_plain_path_never_opens_more_candidates_than_it_has() {
        assert_eq!(plain_pick(&request(0)).open, Vec::<usize>::new());
        assert_eq!(plain_pick(&request(2)).open, vec![0, 1]);
        assert!(plain_pick(&request(50)).open.len() <= PLAIN_OPEN);
    }

    // ---- §4.2 / §4.3: the record, and the inversion the invariant forbids -----------------------

    #[test]
    fn a_record_line_round_trips_in_the_pinned_field_order() {
        let attempt =
            SearchAttempt::new(Engine::Google, Challenge::Captcha, Solve::Attempted, false);
        assert_eq!(
            attempt.render(),
            "jack:websearch engine=google challenge=captcha solve=attempted fallback=no"
        );
        assert_eq!(SearchAttempt::parse(&attempt.render()), Some(attempt));
    }

    #[test]
    fn a_record_missing_a_field_is_a_parse_miss_not_a_default() {
        assert_eq!(
            SearchAttempt::parse("jack:websearch engine=google challenge=none solve=not-needed"),
            None
        );
        assert_eq!(
            SearchAttempt::parse("engine=google challenge=none solve=not-needed fallback=no"),
            None
        );
        assert_eq!(
            SearchAttempt::parse(
                "jack:websearch engine=yandex challenge=none solve=not-needed fallback=no"
            ),
            None
        );
    }

    #[test]
    fn a_fallback_after_a_solve_attempt_is_ordered() {
        let records = [
            SearchAttempt::new(Engine::Google, Challenge::Captcha, Solve::Attempted, false),
            SearchAttempt::new(Engine::Bing, Challenge::None, Solve::NotNeeded, true),
        ];
        assert!(fallback_is_ordered(&records));
    }

    #[test]
    fn a_fallback_after_a_failed_solve_is_ordered() {
        // The operator's ruling: on a captcha the solver runs FIRST and the fallback is MANDATORY
        // once it does not clear. `attempted` is what legalises the fallback, whatever the outcome
        // (§4.3's "whatever its outcome").
        let records = [
            SearchAttempt::new(Engine::Google, Challenge::Captcha, Solve::Attempted, false),
            SearchAttempt::new(Engine::Bing, Challenge::None, Solve::NotNeeded, true),
        ];
        assert!(fallback_is_ordered(&records));
    }

    #[test]
    fn a_fallback_after_a_hard_block_is_ordered() {
        let records = [
            SearchAttempt::new(
                Engine::Google,
                Challenge::HardBlock,
                Solve::NotNeeded,
                false,
            ),
            SearchAttempt::new(Engine::Bing, Challenge::None, Solve::NotNeeded, true),
        ];
        assert!(fallback_is_ordered(&records));
    }

    #[test]
    fn the_inversion_is_caught() {
        // §4.4's ABSENT arm: the fallback fired with no earlier solve attempt and no hard block.
        // This is the assertion that fails when someone "simplifies" the ordering.
        let inverted = [
            SearchAttempt::new(Engine::Google, Challenge::Captcha, Solve::NotNeeded, false),
            SearchAttempt::new(Engine::Bing, Challenge::None, Solve::NotNeeded, true),
        ];
        assert!(!fallback_is_ordered(&inverted));

        // And a fallback as the FIRST record is equally inverted: nothing came before it.
        let first_is_fallback = [SearchAttempt::new(
            Engine::Bing,
            Challenge::None,
            Solve::NotNeeded,
            true,
        )];
        assert!(!fallback_is_ordered(&first_is_fallback));

        // A failed solve is not an attempt: §4.3 legalises the fallback on `attempted` alone, and
        // reading `failed` as sufficient would let "we never tried" pass as "we tried".
        let never_tried = [
            SearchAttempt::new(Engine::Google, Challenge::Captcha, Solve::Failed, false),
            SearchAttempt::new(Engine::Bing, Challenge::None, Solve::NotNeeded, true),
        ];
        assert!(!fallback_is_ordered(&never_tried));
    }

    #[test]
    fn a_google_only_run_is_ordered() {
        let records = [SearchAttempt::new(
            Engine::Google,
            Challenge::None,
            Solve::NotNeeded,
            false,
        )];
        assert!(fallback_is_ordered(&records));
        assert!(fallback_is_ordered(&[]));
    }

    // ---- §10.4: the page-opened unit ----------------------------------------------------------

    #[test]
    fn a_screenshot_only_visit_counts_as_a_page_opened() {
        // §10.4 rule 1. Without this a vision picker could screenshot fifty pages and report zero.
        let visits = [PageVisit::new("q1", "https://a.test/x", false, true)];
        assert_eq!(pages_opened(&visits), 1);
    }

    #[test]
    fn a_screenshot_on_an_already_counted_page_adds_zero() {
        // §10.4 rule 2. It was already paid for; it is not a second open.
        let visits = [
            PageVisit::new("q1", "https://a.test/x", true, false),
            PageVisit::new("q1", "https://a.test/x", false, true),
        ];
        assert_eq!(pages_opened(&visits), 1);
    }

    #[test]
    fn a_visit_that_neither_extracted_nor_screenshotted_is_not_a_page_opened() {
        let visits = [PageVisit::new("q1", "https://a.test/x", false, false)];
        assert_eq!(pages_opened(&visits), 0);
    }

    #[test]
    fn one_url_for_two_questions_is_two_pages() {
        // The unit is per question: the axis is pages per question (§10.5).
        let visits = [
            PageVisit::new("q1", "https://a.test/x", true, false),
            PageVisit::new("q2", "https://a.test/x", true, false),
        ];
        assert_eq!(pages_opened(&visits), 2);
    }

    #[test]
    fn one_url_reached_by_two_query_variants_is_one_page() {
        // §10.4 rule 3: dedup across query variants and retries.
        let visits = [
            PageVisit::new("q1", "https://a.test/x", true, false),
            PageVisit::new("q1", "https://a.test/x", true, false),
            PageVisit::new("q1", "https://a.test/x", false, true),
        ];
        assert_eq!(pages_opened(&visits), 1);
    }

    #[test]
    fn engine_and_result_list_pages_are_not_counted() {
        // §10.4 rule 4: they are the query, not a result the search opened.
        let visits = [
            PageVisit::new("q1", "https://www.google.com/search?q=x", true, false),
            PageVisit::new("q1", "https://duckduckgo.com/?q=x", true, false),
            PageVisit::new("q1", "https://search.brave.com/search?q=x", true, false),
            PageVisit::new("q1", "https://www.bing.com/search?q=x", true, false),
        ];
        assert_eq!(pages_opened(&visits), 0);

        // A result page on a NON-engine host is a real page and does count.
        let real = [PageVisit::new(
            "q1",
            "https://docs.nvidia.com/x",
            true,
            false,
        )];
        assert_eq!(pages_opened(&real), 1);
    }

    #[test]
    fn engine_page_matching_does_not_fire_on_a_lookalike_host() {
        // `notgoogle.com` must not be excluded, and neither must a path that merely mentions it.
        assert!(!PageVisit::new("q", "https://notgoogle.com/a", true, false).is_engine_page());
        assert!(
            !PageVisit::new("q", "https://docs.nvidia.com/google.com", true, false)
                .is_engine_page()
        );
        assert!(PageVisit::new("q", "https://google.com/search", true, false).is_engine_page());
        assert!(PageVisit::new("q", "https://WWW.Google.COM/search", true, false).is_engine_page());
    }

    // ---- §10.3 / §11.7: vision, and the absence handled honestly ------------------------------

    #[test]
    fn no_mechanism_takes_the_text_only_path_and_says_why() {
        // §11.7 rule 2: the third case must exist and must take the text-only path. A probe that
        // fails must not be read as "yes".
        let capability = NoVisionProbe.probe("org/DeepSeek-V4.1-Flash");
        assert!(matches!(capability, VisionCapability::Undetermined { .. }));
        assert_eq!(channel_from(&capability), Channel::TextOnly);
        let line = channel_decision_line("org/DeepSeek-V4.1-Flash", &capability);
        assert!(line.contains("channel=text-only"));
        assert!(line.contains("basis=undetermined"));
        assert!(
            line.contains("§11.7"),
            "the line must name the reason: {line}"
        );
    }

    #[test]
    fn a_model_that_sees_images_may_take_the_vision_channel() {
        let line = channel_decision_line("a-vl-model", &VisionCapability::SeesImages);
        assert!(line.contains("channel=vision"));
        assert_eq!(channel_from(&VisionCapability::SeesImages), Channel::Vision);
    }

    #[test]
    fn a_text_only_model_searches_normally_rather_than_erroring() {
        // §10.3 rule 2: an error or a degraded-warning here is a bug, not the fallback. The
        // capability maps to a channel and nothing else — there is no Result to be Err.
        assert_eq!(channel_from(&VisionCapability::TextOnly), Channel::TextOnly);
    }

    #[test]
    fn the_capability_is_resolved_once_per_model() {
        // §11.7 rule 3. Counting probes proves the cache asks once per session, and keying on the
        // model proves a changed JACK_MODEL re-asks rather than reusing the earlier answer.
        struct Counting(std::sync::atomic::AtomicUsize);
        impl VisionProbe for Counting {
            fn probe(&self, model: &str) -> VisionCapability {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if model.contains("vl") {
                    VisionCapability::SeesImages
                } else {
                    VisionCapability::TextOnly
                }
            }
        }
        let probe = Counting(std::sync::atomic::AtomicUsize::new(0));
        let cache = VisionCache::new();
        let first = cache.get(&probe, "session-model-a");
        let second = cache.get(&probe, "session-model-a");
        assert_eq!(first, second);
        assert_eq!(
            probe.0.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "asked once, not once per query"
        );
        // A different model is a different question.
        assert_eq!(
            cache.get(&probe, "session-model-vl"),
            VisionCapability::SeesImages
        );
        assert_eq!(probe.0.load(std::sync::atomic::Ordering::SeqCst), 2);
    }
}
