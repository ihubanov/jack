//! #562 piece C — the **Hunch capability-probe result cache**.
//!
//! Jack must decide *how* the Hunch judge runs from what the provider **actually** supports — are
//! there logprobs, is a JSON-schema constraint honoured, does the model only "think", how many
//! `top_logprobs` does the endpoint accept — rather than from a hard-coded table of provider
//! assumptions. The reliable way to learn that is to **ask Hunch** with `hunch probe --json`.
//!
//! **v2.3.0 answers it; the module is live, not inert.** Until #562 bumped the pin, no released
//! Hunch had the subcommand: the v2.2.0 bundle and the v2.1.0 it replaced both printed their help
//! banner and exited 2 for `probe --json`, and neither shipped a `probe` module. `bundle.lock` now
//! pins `HUNCH_TAG=v2.3.0`, which ships `hunch/probe.py` and answers with schema `hunch.probe/1`
//! (verified: a bundled v2.3.0 returns a payload carrying `mode`, `env` and `capabilities`).
//!
//! One trap cost a rediscovery, and it is Jack's, not Hunch's: the zipapp's entry point is our OWN
//! `scripts/hunch-zipapp-main.py`, which dispatches a fixed list of subcommands. It did not list
//! `probe`, so a correct v2.3.0 still fell through to the help banner and exited 2 — the upstream
//! module was present and unreachable. Any new upstream subcommand needs an arm there. When the
//! child genuinely has no `probe`, [`CommandProbe`] still reports [`Unsupported`] and the caller
//! keeps its static defaults, which is a correct answer rather than a fault.
//!
//! Because the payload does not exist yet, [`ProbeResult::from_json_object`] accepts **both**
//! shapes: the capability booleans under a nested `capabilities` object (`logprobs`,
//! `constraint_enforced`, `thinks_first`) and at the top level, with `max_top_logprobs` and
//! `chat_url` top level either way. That is tolerance for an unestablished wire shape, not a claim
//! about what Hunch emits — when v2.3.0 lands, the pin is the thing to check.
//!
//! # The contract
//!
//! * **Fail soft.** A corrupt, unreadable, or unwritable cache degrades to "probe needed". Nothing
//!   here panics and nothing here blocks a turn. Every cache write error is returned to the caller
//!   and may be ignored.
//! * **A failed parse is a miss, not an error.** A payload that is not JSON, or is JSON that does
//!   not match [`ProbeResult`], produces [`ProbeOutcome::Failed`] and leaves the cache untouched.
//! * **A future payload still parses.** Fields [`ProbeResult`] does not name are kept in
//!   [`ProbeResult::raw`] instead of failing the parse, and every named field is `#[serde(default)]`
//!   so a v2.4.0 that drops one still deserialises.
//! * **No invented wire vocabulary.** This module knows the args (`probe --json`) and nothing else:
//!   what Hunch reads from the environment is the call site's business, passed through
//!   [`ProbeRequest::extra_env`]. That keeps the surface free of any env knowledge.
//!
//! # Where the cache lives
//!
//! `$JACK_CONFIG_DIR/hunch-probe/probe-cache.json`, else `$HOME/.jack/hunch-probe/probe-cache.json`.
//!
//! The **parent** follows the config-home precedent of
//! [`crate::judge_capture`]`::capture_path_from`
//! (`jack_config::resolve_config_home(get(CONFIG_DIR_KEYS), home)`), so a scratch home keeps its
//! probe cache beside its own debug sink and vector store. The **sub-directory plus one file**
//! follows the `dynmem` sibling (`<config_home>/dynmem`, `crate::open`) rather than a flat
//! `~/.jack/hunch-probe.json`: this is a persistent machine-global store, not a session artifact,
//! and giving it its own directory leaves room for the per-key files a later revision may want.
//!
//! # Not implemented here
//!
//! Provider URL classification and the mode decision table belong to `judge_provider.rs` /
//! `judge_child.rs` (a parallel worker owns them). This module answers only "what does this Hunch
//! say the provider does", and how to remember that answer.

use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// The cache's sub-directory under the config home: `<config_home>/hunch-probe`.
pub const CACHE_DIR_NAME: &str = "hunch-probe";

/// The cache file inside [`CACHE_DIR_NAME`].
pub const CACHE_FILE_NAME: &str = "probe-cache.json";

/// The on-disk schema version. A file carrying any other version is a **miss**, not an error, so a
/// future layout can land without a migration step.
pub const CACHE_VERSION: u32 = 1;

/// How many keys the cache keeps. Each entry is small and one user has a handful of
/// `(backend, model)` pairs, so this is a guard against unbounded growth, not a working limit.
/// Beyond it the **oldest** entry is dropped.
pub const MAX_ENTRIES: usize = 64;

/// The default probe timeout. A probe is one small model round trip; a child that has not answered
/// in this long is killed, because a probe must never hold up a turn indefinitely.
pub const DEFAULT_PROBE_TIMEOUT_MS: u64 = 30_000;

/// The subcommand the child must answer: `jack-hunch probe --json`.
pub const PROBE_ARGS: [&str; 2] = ["probe", "--json"];

/// The stderr fragments a CLI emits when it does not know the `probe` subcommand, lowercased.
///
/// These are the shapes `argparse` (which the bundled zipapp uses) and clap produce for an
/// unrecognised subcommand. They are matched **only together with the word `probe`**, so an
/// unrelated argument error on a Hunch that *does* have `probe` is not mistaken for "unsupported".
const NO_PROBE_MARKERS: [&str; 7] = [
    "invalid choice",
    "unrecognized arguments",
    "no such command",
    "unknown command",
    "unknown subcommand",
    "invalid subcommand",
    "no such subcommand",
];

/// What one probe learned about one `(backend_url, model, hunch_version)`.
///
/// Every field is defaulted, so a payload that omits one (a later Hunch dropping a field, or a
/// provider that reports only some capabilities) still deserialises. Anything this struct does not
/// name is preserved in [`ProbeResult::raw`] rather than rejected — a future field must not be able
/// to turn a probe into a parse failure.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ProbeResult {
    /// The endpoint returns `logprobs` for the completion. Without it only `sample` is available.
    pub logprobs: bool,
    /// The provider **honoured** the JSON-schema constraint. `false` with `logprobs` is still usable
    /// (`one_token` with `constrained=false`, the OpenRouter open-model case).
    pub constraint_honoured: bool,
    /// The model only produces reasoning/thinking output and cannot answer in one token.
    pub thinks_only: bool,
    /// The largest `top_logprobs` the endpoint accepts, when the probe could determine it.
    pub max_top_logprobs: Option<u8>,
    /// The chat-completions URL the probe resolved, when the shape is not the `/v1` default (Gemini,
    /// Azure).
    pub chat_url: Option<String>,
    /// Every field the payload carried that this struct does not name.
    ///
    /// Captured by `#[serde(flatten)]`, so it is written back **inline**. It holds **only** the
    /// fields this struct does not name — a known field must never be duplicated here, because
    /// flattening would then emit the same key twice and the entry could not be read back. It is
    /// always a JSON object here (an empty map when the payload had no extras);
    /// [`ProbeResult::canonical`] coerces a caller-supplied `Null` so a flattened write can never
    /// fail.
    #[serde(flatten)]
    pub raw: Value,
}

/// The keys [`ProbeResult`] names itself. Anything else in a payload belongs to
/// [`ProbeResult::raw`].
const NAMED_FIELDS: [&str; 5] = [
    "logprobs",
    "constraint_honoured",
    "thinks_only",
    "max_top_logprobs",
    "chat_url",
];

impl Default for ProbeResult {
    fn default() -> Self {
        Self {
            logprobs: false,
            constraint_honoured: false,
            thinks_only: false,
            max_top_logprobs: None,
            chat_url: None,
            raw: Value::Object(Map::new()),
        }
    }
}

impl ProbeResult {
    /// A result with the three flags and nothing else — the shape most tests want.
    #[must_use]
    pub fn new(
        logprobs: bool,
        constraint_honoured: bool,
        thinks_only: bool,
        max_top_logprobs: Option<u8>,
        chat_url: Option<String>,
    ) -> Self {
        Self {
            logprobs,
            constraint_honoured,
            thinks_only,
            max_top_logprobs,
            chat_url,
            ..Self::default()
        }
    }

    /// The value with `raw` forced to a JSON object, so serialising it can never fail.
    ///
    /// `#[serde(flatten)]` requires a map. A caller that built a result by hand with
    /// `raw: Value::Null` would otherwise make every cache write error out and silently never
    /// persist — a miss that looks like a broken cache. Coercing here makes the write total.
    #[must_use]
    pub fn canonical(&self) -> Self {
        let mut canonical = self.clone();
        if !canonical.raw.is_object() {
            canonical.raw = Value::Object(Map::new());
        }
        canonical
    }

    /// The judging mode `hunch.probe/1` selected, when the payload named one.
    ///
    /// `mode` is a top-level string in the real payload (`one_token` / `deliberate` / `sample` /
    /// `unsupported`) and is not a named field of this struct, so it arrives in [`Self::raw`]. It is
    /// returned verbatim rather than parsed into an enum: a mode spelled by a future Hunch must stay
    /// readable, and the caller decides what it means.
    #[must_use]
    pub fn mode(&self) -> Option<&str> {
        self.raw.get("mode").and_then(Value::as_str)
    }

    /// Whether the probe found no usable mode at all (`mode == "unsupported"`).
    ///
    /// This is the visible-off signal: #562 requires Hunch be turned off **visibly** in that case,
    /// never left running to answer nothing.
    #[must_use]
    pub fn is_unsupported(&self) -> bool {
        self.mode().is_some_and(|mode| mode == "unsupported")
    }

    /// The `hunch_version` the probe reported, when it named one.
    ///
    /// It is part of [`ProbeKey`] rather than of the measurements, so the caller can tell a result
    /// written by a different Hunch from a stale one on the same version.
    #[must_use]
    pub fn hunch_version(&self) -> Option<&str> {
        self.raw.get("hunch_version").and_then(Value::as_str)
    }

    /// The `HUNCH_*` environment the probe said to set, exactly as it returned them.
    ///
    /// #562's rule is "set exactly the `env` it returns". This is therefore a pass-through, not a
    /// re-derivation: a second mode table inside Jack would be a second thing to keep in step with
    /// Hunch, and producing it in two places is how the two would drift.
    ///
    /// `HUNCH_MODE` is deliberately **excluded**. It cannot travel through the spawn's environment:
    /// the zipapp assigns `HUNCH_MODE` from the managed config *after* the environment is applied
    /// and would overwrite an inherited value, so that key is written into the config file instead
    /// (see [`crate::judge_child`]).
    #[must_use]
    pub fn env(&self) -> Vec<(String, String)> {
        let Some(env) = self.raw.get("env").and_then(Value::as_object) else {
            return Vec::new();
        };
        // The three keys Hunch documents as environment, in a stable order. `HUNCH_MODE` is the
        // excluded fourth; anything else the payload carries is not a name this Jack knows how to
        // set, and silently forwarding it could set a variable Hunch never reads.
        [
            "HUNCH_CONSTRAINED",
            "HUNCH_MAX_TOP_LOGPROBS",
            "HUNCH_EXTRA_BODY",
        ]
        .into_iter()
        .filter_map(|name| {
            env.get(name)
                .and_then(Value::as_str)
                .map(|value| (name.to_string(), value.to_string()))
        })
        .collect()
    }

    /// Read a result out of any JSON **object**, tolerantly.
    ///
    /// The three capability booleans are accepted **nested** under `capabilities` (`logprobs`,
    /// `constraint_enforced`, `thinks_first`) or **flat** at the top level; `max_top_logprobs` and
    /// `chat_url` are top level in both. No Hunch emits this payload yet (module header), so the
    /// tolerance is what keeps a guess from becoming a silent wrong answer.
    ///
    /// The derive parse is strict about types (`max_top_logprobs: 1000` is not a `u8`); a provider
    /// that reports something unexpected must still yield a usable result rather than a parse
    /// failure, so each field is taken only when it has the right shape. The named keys are then
    /// **removed** from the payload, and whatever is left becomes [`ProbeResult::raw`] — so a value
    /// of the wrong type is preserved (as an extra) rather than silently lost, and a known key is
    /// never duplicated. Returns `None` for a non-object, which the caller turns into a miss.
    #[must_use]
    pub fn from_json_object(value: &Value) -> Option<Self> {
        let mut extras = value.as_object()?.clone();
        // **No Hunch emits this payload yet** (see the module header), so the booleans are read
        // from whichever of the two plausible shapes is present: nested under `capabilities`, or
        // flat at the top level. Tolerating both is the whole point — guessing one shape and
        // defaulting the other to `false` produces a confident wrong answer rather than "unmeasured",
        // and a wrong `false` here is the expensive direction: row (c) (logprobs without an honoured
        // constraint — the OpenRouter case) becomes unselectable and every hosted backend falls
        // through to row (e), Hunch off.
        //
        // Nested wins when both are present, because a payload that carries a `capabilities`
        // object is unambiguously describing capabilities there.
        let caps = extras.get("capabilities").and_then(Value::as_object);
        let cap_bool = |name: &str, flat_name: &str| {
            caps.and_then(|caps| caps.get(name))
                .and_then(Value::as_bool)
                .or_else(|| extras.get(flat_name).and_then(Value::as_bool))
                .unwrap_or(false)
        };
        let logprobs = cap_bool("logprobs", "logprobs");
        let constraint_honoured = cap_bool("constraint_enforced", "constraint_honoured");
        // `thinks_first` is the nested spelling and has the same polarity as `thinks_only`: true
        // means the model opens a scratchpad instead of answering, so it maps across unnegated.
        let thinks_only = cap_bool("thinks_first", "thinks_only");
        // These two are top level in both shapes.
        let max_top_logprobs = extras
            .get("max_top_logprobs")
            .and_then(Value::as_u64)
            .and_then(|n| u8::try_from(n).ok());
        let chat_url = extras
            .get("chat_url")
            .and_then(Value::as_str)
            .map(str::to_string);
        // Every key this struct owns is REMOVED from the extras, whether or not it was
        // interpretable. A named key must never also live in `raw`: flattening would then emit the
        // same key twice, and a duplicate makes the entry unreadable — a write that silently never
        // lands. An uninterpretable value for a *known* key is therefore dropped, not duplicated;
        // a key this struct does not know is preserved verbatim, which is the forward-compatibility
        // case that matters.
        for name in NAMED_FIELDS {
            extras.remove(name);
        }
        Some(Self {
            logprobs,
            constraint_honoured,
            thinks_only,
            max_top_logprobs,
            chat_url,
            raw: Value::Object(extras),
        })
    }
}

/// Why a Hunch cannot be probed at all.
///
/// This is deliberately **not** an error: it is what **every** released Hunch answers today —
/// checked 2026-11-13 against the pinned v2.2.0 bundle and the v2.1.0 before it, neither of which
/// has a `probe` subcommand — and it is also the answer from any deployment whose child is not the
/// bundled zipapp. The caller proceeds with its static defaults and asks again on a later turn, so
/// a Hunch upgrade (v2.3.0) is picked up without touching the cache.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unsupported {
    /// No child path was configured, so there was nothing to ask. The scaffold's default.
    NoChild,
    /// The child exists but could not be started (not executable, missing interpreter, …).
    Spawn(String),
    /// The child ran and rejected `probe` — this Hunch has no such subcommand (every release
    /// through v2.2.0).
    NoProbeSubcommand {
        /// The child's exit code, when it had one.
        code: Option<i32>,
        /// The child's own diagnostic, trimmed, for the operator to see.
        detail: String,
    },
}

impl Unsupported {
    /// A one-line reason for a debug sink.
    #[must_use]
    pub fn reason(&self) -> String {
        match self {
            Self::NoChild => "no hunch child configured".to_string(),
            Self::Spawn(err) => format!("spawn failed: {err}"),
            Self::NoProbeSubcommand { code, detail } => format!(
                "no `probe` subcommand (status {}): {detail}",
                code.map_or_else(|| "none".to_string(), |c| c.to_string())
            ),
        }
    }
}

/// What one call to the probe seam produced.
#[derive(Debug, Clone, PartialEq)]
pub enum ProbeOutcome {
    /// The child answered `probe --json` with a result.
    Ok(ProbeResult),
    /// This Hunch does not support probing — a build whose `hunch --help` does not list `probe`.
    /// Every released Hunch is that build today. Never an error.
    Unsupported(Unsupported),
    /// The child claims to support `probe` but produced nothing usable (non-JSON, empty, timeout).
    /// The cache is left untouched so the next turn asks again.
    Failed(String),
}

impl ProbeOutcome {
    /// Whether the outcome carries a result.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }

    /// The result, if the probe produced one. A miss and an unsupported child are both `None`.
    #[must_use]
    pub fn result(&self) -> Option<&ProbeResult> {
        match self {
            Self::Ok(result) => Some(result),
            _ => None,
        }
    }
}

/// The cache key: one probe per `(backend_url, model, hunch_version)` (#562).
///
/// All three parts are compared, because each changes the answer independently: a new endpoint is a
/// different provider, a new model is different capabilities on the same provider, and a new Hunch
/// version may ask and interpret differently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeKey {
    /// Base URL of the backend, without a trailing slash.
    pub backend_url: String,
    /// The model name as Jack sends it.
    pub model: String,
    /// The Hunch version that produced the result, when known. `None` is its own bucket — an
    /// unknown version must not be conflated with any specific one.
    pub hunch_version: Option<String>,
}

impl ProbeKey {
    /// Build a key, normalising only what is provably cosmetic: surrounding whitespace and a
    /// trailing slash on the URL. Everything else is compared verbatim, so a model rename is a miss
    /// rather than a stale hit.
    #[must_use]
    pub fn new(
        backend_url: impl Into<String>,
        model: impl Into<String>,
        hunch_version: Option<String>,
    ) -> Self {
        let backend_url = backend_url.into();
        let model = model.into();
        Self {
            backend_url: backend_url.trim().trim_end_matches('/').to_string(),
            model: model.trim().to_string(),
            hunch_version: hunch_version.map(|version| version.trim().to_string()),
        }
    }
}

/// Everything the probe invocation needs.
///
/// `extra_env` is where the call site passes whatever Hunch reads — `HUNCH_CONSTRAINED`,
/// `HUNCH_MAX_TOP_LOGPROBS`, `HUNCH_EXTRA_BODY`, `HUNCH_CHAT_URL`, the backend URL and key. Keeping
/// them out of this module means Hunch's env surface can change without editing it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeRequest {
    /// The key this request answers, and the one the result is cached under.
    pub key: ProbeKey,
    /// The `jack-hunch` executable or zipapp to spawn. `None` means "no child", which is
    /// [`Unsupported::NoChild`] rather than an error.
    pub child: Option<PathBuf>,
    /// How long the child may take before it is killed. `0` is floored to 1 ms.
    pub timeout_ms: u64,
    /// Environment variables to set on the child, above the inherited environment.
    pub extra_env: Vec<(String, String)>,
}

impl ProbeRequest {
    /// A request for `key` spawning `child`, with the default timeout and no extra environment.
    #[must_use]
    pub fn new(key: ProbeKey, child: Option<PathBuf>) -> Self {
        Self {
            key,
            child,
            timeout_ms: DEFAULT_PROBE_TIMEOUT_MS,
            extra_env: Vec::new(),
        }
    }
}

/// The injectable probe seam: something that can answer "what does this Hunch support".
///
/// Production uses [`CommandProbe`]; tests use a fake, and a build with no child uses
/// [`NoProbeChild`]. Implementors must be non-panicking and must return
/// [`ProbeOutcome::Unsupported`] — not [`ProbeOutcome::Failed`] — when the child has no `probe`.
pub trait ProbeChild: Send + Sync {
    /// Ask the child. Never panics.
    fn probe(&self, request: &ProbeRequest) -> ProbeOutcome;
}

/// A [`ProbeChild`] that has no child: every call is [`Unsupported::NoChild`].
///
/// This is what a caller gets before provisioning names a `jack-hunch`, so the scaffold can be
/// wired in today and answer from the pinned bundle's `probe`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoProbeChild;

impl ProbeChild for NoProbeChild {
    fn probe(&self, _request: &ProbeRequest) -> ProbeOutcome {
        ProbeOutcome::Unsupported(Unsupported::NoChild)
    }
}

/// The real seam: spawn `jack-hunch probe --json` and parse its stdout.
///
/// The bundled child is spawned **directly** — `judge_child.rs` runs `Command::new(<jack-hunch>)`
/// with no interpreter of its own, and the install shim `exec`s its arguments unmodified — so
/// `probe --json` reaches the zipapp as written. There is no interpreter or zipapp logic to reuse.
///
/// `HUNCH_MODE` is scrubbed for the same reason the judge spawn scrubs it (#454): it is Hunch's own
/// judging mode, exported by some deployments for their own use, and a probe must not inherit it.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommandProbe;

impl ProbeChild for CommandProbe {
    fn probe(&self, request: &ProbeRequest) -> ProbeOutcome {
        match run_child(
            request.child.as_deref(),
            &PROBE_ARGS,
            &request.extra_env,
            request.timeout_ms,
        ) {
            ChildRun::NoChild => ProbeOutcome::Unsupported(Unsupported::NoChild),
            ChildRun::Spawn(err) => ProbeOutcome::Unsupported(Unsupported::Spawn(err)),
            ChildRun::Wait(err) => ProbeOutcome::Failed(format!("probe child: {err}")),
            ChildRun::Output(output) => classify(&output),
        }
    }
}

/// What [`run_child`] produced: a finished child, or the reason there is none.
#[derive(Debug)]
pub enum ChildRun {
    /// The child ran to completion (or was killed at the deadline) and its pipes were drained.
    Output(Output),
    /// No child path was configured.
    NoChild,
    /// The child exists but could not be started.
    Spawn(String),
    /// The child started but waiting on it failed (a `kill`/`wait` I/O error).
    Wait(String),
}

/// Spawn a bundled Hunch child with one verb and collect its output — **the** spawn discipline for
/// every caller that talks to the zipapp.
///
/// This is the single implementation of three things that are easy to get subtly wrong once and
/// then forked wrong in a second copy: the `HUNCH_MODE` scrub (#454, see [`CommandProbe`]), the
/// `ETXTBSY` retry (see [`spawn_with_busy_retry`]), and the **bounded** wait with concurrently
/// drained pipes (see [`wait_with_timeout`] — the part that keeps a wedged child from stalling a
/// turn).
///
/// [`CommandProbe`] drives `probe --json` through it and [`crate::judge_qualify`] drives `qualify`
/// through it, so neither owns a spawn of its own and a fix here reaches both.
///
/// The child is spawned **directly** — `judge_child.rs` runs `Command::new(<jack-hunch>)` with no
/// interpreter of its own, and the install shim `exec`s its arguments unmodified — so the verb
/// reaches the zipapp as written. Never panics.
pub fn run_child(
    child: Option<&Path>,
    args: &[&str],
    extra_env: &[(String, String)],
    timeout_ms: u64,
) -> ChildRun {
    let Some(child_path) = child else {
        return ChildRun::NoChild;
    };
    let mut command = Command::new(child_path);
    command
        .args(args)
        .env_remove("HUNCH_MODE")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (name, value) in extra_env {
        command.env(name, value);
    }
    let child = match spawn_with_busy_retry(&mut command) {
        Ok(child) => child,
        Err(err) => return ChildRun::Spawn(err.to_string()),
    };
    match wait_with_timeout(child, timeout_ms) {
        Ok(output) => ChildRun::Output(output),
        Err(err) => ChildRun::Wait(err.to_string()),
    }
}

/// Spawn `command`, retrying the one error that is **transient by definition**.
///
/// `ETXTBSY` ("Text file busy") means the binary being executed still has a write end open
/// somewhere. That happens on this exact path in the real world — an installer rewriting the
/// bundled Hunch zipapp while a turn probes it — and it happens in this module's own tests, where a
/// sibling thread's `fork` inherits a write descriptor for the scratch script it just wrote.
///
/// Retrying matters more than it looks: [`ProbeOutcome`] has no "ask me again" state, so a spawn
/// error becomes `Unsupported(Spawn(..))` — a *conclusion*, cached per `(backend_url, model,
/// hunch_version)` and resolved once per transport lifetime. Letting a momentary `ETXTBSY` through
/// would therefore turn Hunch off for the whole session over a file that was busy for a
/// millisecond. A few short retries cost nothing in the success path and remove that failure mode.
///
/// Only `ETXTBSY` is retried. A missing binary or an absent interpreter is a real answer and must
/// still classify as unsupported on the first attempt.
fn spawn_with_busy_retry(command: &mut Command) -> io::Result<Child> {
    // 4 attempts over ~35 ms: comfortably longer than a concurrent `exec` or an installer's
    // rename, and far inside the probe's own timeout.
    const RETRIES: usize = 4;
    let mut delay = Duration::from_millis(5);
    let mut last = None;
    for attempt in 0..=RETRIES {
        match command.spawn() {
            Ok(child) => return Ok(child),
            Err(err) => {
                if err.raw_os_error() != Some(26) {
                    return Err(err);
                }
                last = Some(err);
            }
        }
        if attempt < RETRIES {
            std::thread::sleep(delay);
            delay *= 2;
        }
    }
    // Every attempt hit ETXTBSY. Report it rather than looping: the caller turns it into a visible
    // skip, and the next turn probes again.
    Err(last.expect("a retried loop records its error"))
}

/// Wait for `child`, killing it at the deadline, with stdout/stderr drained concurrently so a
/// child that fills a pipe buffer cannot deadlock against our wait.
///
/// The readers are joined **only when the child exited on its own**. A killed child can leave a
/// grandchild that inherited the write end of the pipes (a shell child is the normal case), and a
/// `read_to_end` would then block until that grandchild let go — which would make the "timeout"
/// unbounded and the whole probe a turn-stalling hazard. On the timeout arm the reader threads are
/// detached and the bytes read so far are dropped: a killed probe is a miss, and a miss needs no
/// output.
fn wait_with_timeout(mut child: Child, timeout_ms: u64) -> io::Result<Output> {
    fn drain<R: Read + Send + 'static>(
        pipe: Option<R>,
    ) -> Option<std::thread::JoinHandle<Vec<u8>>> {
        pipe.map(|mut pipe| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let _ = pipe.read_to_end(&mut buf);
                buf
            })
        })
    }

    let out_reader = drain(child.stdout.take());
    let err_reader = drain(child.stderr.take());
    let deadline = Instant::now() + Duration::from_millis(timeout_ms.max(1));
    let (status, finished) = loop {
        if let Some(status) = child.try_wait()? {
            break (status, true);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            break (child.wait()?, false);
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // Join the readers only for a child that finished. A `join` here for the killed case could wait
    // on a grandchild holding the pipe, defeating the timeout above.
    let (stdout, stderr) = if finished {
        let join = |handle: Option<std::thread::JoinHandle<Vec<u8>>>| {
            handle.map_or_else(Vec::new, |handle| handle.join().unwrap_or_default())
        };
        (join(out_reader), join(err_reader))
    } else {
        (Vec::new(), Vec::new())
    };
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// Turn one finished child into an outcome.
///
/// The order matters: a **result on stdout wins** even on a non-zero exit, because a Hunch that
/// printed JSON answered the question. Then "this Hunch has no `probe`" ([`Unsupported`]); then
/// "this Hunch has `probe` and it broke" ([`ProbeOutcome::Failed`]).
///
/// One exception to "JSON on stdout wins": v2.3.0's `probe --json` reports a failed probe as a JSON
/// **error object** on stdout (`{"error":{"code":…,"message":…}}`, `hunch/probe.py:200`) *and*
/// exits 2. That is an object, so a bare parse would accept it and yield a result whose every
/// capability is `false` — a failed probe stated as a confident measurement, which is precisely the
/// wrong answer this module exists to avoid. It is read as [`ProbeOutcome::Failed`] instead.
#[must_use]
pub fn classify(output: &Output) -> ProbeOutcome {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if let Ok(parsed) = serde_json::from_str::<Value>(stdout.trim()) {
        // A JSON *error* envelope is Hunch telling us the probe did not complete.
        if let Some(error) = parsed.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| truncate(&error.to_string(), 200), str::to_string);
            let code = error
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            return ProbeOutcome::Failed(format!(
                "the probe failed on Hunch's side ({code}): {message}"
            ));
        }
        if let Some(result) = ProbeResult::from_json_object(&parsed) {
            return ProbeOutcome::Ok(result);
        }
        return ProbeOutcome::Failed(format!(
            "probe stdout was JSON but not an object: {}",
            truncate(stdout.trim(), 200)
        ));
    }
    if let Some(unsupported) = unsupported_from(output, &stdout, &stderr) {
        return ProbeOutcome::Unsupported(unsupported);
    }
    let detail = if stderr.trim().is_empty() {
        stdout.trim()
    } else {
        stderr.trim()
    };
    ProbeOutcome::Failed(format!(
        "probe produced no JSON (status {}){}",
        output
            .status
            .code()
            .map_or_else(|| "signal".to_string(), |code| code.to_string()),
        if detail.is_empty() {
            String::new()
        } else {
            format!(": {}", truncate(detail, 300))
        }
    ))
}

/// Decide whether a child that produced no JSON simply does not have the subcommand.
///
/// Two arms, because a CLI announces "I do not have that" in two different ways and a probe must
/// read both as [`Unsupported`] rather than as a broken Hunch:
///
/// 1. **The subcommand is named and rejected** — `argparse`'s `invalid choice: 'probe'` / clap's
///    `unrecognized subcommand`. Requires both a marker **and** the literal `probe`, so a
///    different argument error on a probe-capable Hunch is not misread.
/// 2. **The child printed the inventory it DOES support** — an older zipapp treats any
///    unrecognised invocation as a request for help: exit 2, empty stdout, its shipped modes on
///    stderr. The outer CLI never sees the word `probe` (the inner `hunch` parser absorbs it), so
///    arm 1 cannot fire. Recognised by exit **2**, an **empty stdout**, and a non-empty stderr.
///
///    The empty-stdout requirement is not cosmetic. Once Hunch has `probe`, exit 2 also means "the
///    probe itself failed" (`hunch/probe.py:199` returns 2 on any `HunchError`), and that path
///    writes to **stdout** in `--json` mode. Without the stdout check a failed probe on a
///    probe-capable Hunch would be filed as "this Hunch has no probe" and the caller would keep
///    static defaults forever while silently never retrying — a fault reported as a capability.
///    With it, a probe that genuinely broke falls through to [`ProbeOutcome::Failed`] and is
///    re-probed, which is what the caller needs.
///
/// Exit **0** with no JSON is deliberately *not* `Unsupported`: a Hunch that claims success and
/// prints nothing usable is broken, and reporting that as "cannot be probed" would hide a real
/// fault behind the no-probe answer.
fn unsupported_from(output: &Output, stdout: &str, stderr: &str) -> Option<Unsupported> {
    let haystack = format!("{stdout}\n{stderr}").to_lowercase();
    let named_probe = haystack.contains("probe")
        && NO_PROBE_MARKERS
            .iter()
            .any(|marker| haystack.contains(marker));
    let help_for_unknown_invocation =
        output.status.code() == Some(2) && stdout.trim().is_empty() && !stderr.trim().is_empty();
    if !(named_probe || help_for_unknown_invocation) {
        return None;
    }
    Some(Unsupported::NoProbeSubcommand {
        code: output.status.code(),
        detail: truncate(stderr.trim(), 300),
    })
}

/// The first `max` chars of `text`, marked when cut. A child's diagnostic can be arbitrarily long
/// and this string ends up in a debug sink.
fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head}…")
}

/// Why a cached result is being dropped, so the call site says *why* it re-probed.
///
/// The three reasons are the ones #562 names as re-probe triggers. Recording the reason rather than
/// a bare `clear` keeps the log honest, and keeps the call sites from having to guess a vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidateReason {
    /// The judge came back `off_label` — the model answered outside the labels the constraint
    /// should have made impossible, so the constraint may not be honoured after all.
    OffLabel,
    /// Logprobs were missing on repeated calls, so the endpoint does not really return them.
    RepeatedMissingLogprobs,
    /// A `400` named a request field, so a setting the probe claimed was accepted is not.
    Http400NamesField,
}

impl InvalidateReason {
    /// The stable lowercase tag for a log line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OffLabel => "off_label",
            Self::RepeatedMissingLogprobs => "repeated_missing_logprobs",
            Self::Http400NamesField => "http_400_names_field",
        }
    }

    /// Every reason, for tests and for a call site that wants to enumerate the triggers.
    #[must_use]
    pub fn all() -> [Self; 3] {
        [
            Self::OffLabel,
            Self::RepeatedMissingLogprobs,
            Self::Http400NamesField,
        ]
    }
}

impl std::fmt::Display for InvalidateReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One cached probe result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct ProbeEntry {
    key: ProbeKey,
    result: ProbeResult,
    /// A monotonically increasing stamp, only used to pick the oldest entry for eviction. Not a
    /// wall-clock time: the cache has no reason to care when, only which came first.
    stored_seq: u64,
}

/// The on-disk document.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    entries: Vec<ProbeEntry>,
}

/// The persistent probe cache, rooted at a directory.
///
/// Every method is fail-soft: [`ProbeCache::get`] returns `None` on any read or parse problem (a
/// miss, which re-probes), and [`ProbeCache::store`] returns an [`io::Result`] the caller may
/// ignore without affecting the turn.
#[derive(Debug, Clone)]
pub struct ProbeCache {
    root: PathBuf,
}

impl ProbeCache {
    /// A cache rooted at `root` (`<config_home>/hunch-probe` in production).
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The production cache, rooted at the config home.
    ///
    /// `None` only when neither `JACK_CONFIG_DIR` nor `HOME` resolves — there is nowhere to write,
    /// so there is no cache and every lookup is a miss.
    #[must_use]
    pub fn from_env() -> Option<Self> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        cache_root_from(
            jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS).as_deref(),
            home.as_deref(),
        )
        .map(Self::new)
    }

    /// The directory holding the cache file.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The cache file path.
    #[must_use]
    pub fn path(&self) -> PathBuf {
        self.root.join(CACHE_FILE_NAME)
    }

    /// Every entry currently readable, as `(key, result)` pairs. Unreadable, absent,
    /// other-versioned, and unparseable files all yield an empty set — the caller cannot tell them
    /// apart, and does not need to.
    ///
    /// The pairs are returned rather than the internal record so the on-disk shape (including its
    /// eviction stamp) stays private to this module.
    #[must_use]
    pub fn entries(&self) -> Vec<(ProbeKey, ProbeResult)> {
        let Ok(bytes) = std::fs::read(self.path()) else {
            return Vec::new();
        };
        let Ok(file) = serde_json::from_slice::<CacheFile>(&bytes) else {
            return Vec::new();
        };
        if file.version != CACHE_VERSION {
            return Vec::new();
        }
        file.entries
            .into_iter()
            .map(|entry| (entry.key, entry.result))
            .collect()
    }

    /// The cached result for `key`, or `None` (which means: probe).
    #[must_use]
    pub fn get(&self, key: &ProbeKey) -> Option<ProbeResult> {
        self.entries()
            .into_iter()
            .find(|(cached, _)| cached == key)
            .map(|(_, result)| result)
    }

    /// Remember `result` for `key`, replacing any previous answer and evicting the oldest entry
    /// beyond [`MAX_ENTRIES`].
    ///
    /// The file is replaced atomically (write a pid+seq temp, then rename), following
    /// [`crate::open`]`::remove_open`, so a reader never sees a half-written file and two Jack
    /// processes can never publish each other's partial temp. The read-modify-write is
    /// last-writer-wins: the exposure is a *lost store*, never a corrupt file.
    pub fn store(&self, key: &ProbeKey, result: &ProbeResult) -> io::Result<()> {
        // Read the raw records, so the eviction stamp survives a read-modify-write.
        let mut entries = self.records();
        let seq = next_seq();
        entries.retain(|entry| &entry.key != key);
        entries.push(ProbeEntry {
            key: key.clone(),
            result: result.canonical(),
            stored_seq: seq,
        });
        if entries.len() > MAX_ENTRIES {
            entries.sort_by_key(|entry| entry.stored_seq);
            let excess = entries.len() - MAX_ENTRIES;
            entries.drain(..excess);
        }
        self.write(&entries)
    }

    /// Drop the entry for `key` because `reason` says the cached answer is no longer trustworthy.
    ///
    /// Clearing is unconditional and fails soft: a missing or corrupt cache has nothing to clear,
    /// and the rewrite then leaves a valid (empty) file behind. Returns whether an entry was
    /// actually removed, so a caller can log a re-probe only when there was something to drop
    /// (naming `reason`, so the log says why).
    pub fn invalidate(&self, key: &ProbeKey, reason: InvalidateReason) -> bool {
        let mut entries = self.records();
        let before = entries.len();
        entries.retain(|entry| &entry.key != key);
        let removed = entries.len() != before;
        if removed {
            debug_reason(key, reason);
            let _ = self.write(&entries);
        }
        removed
    }

    /// The raw records, including their eviction stamp — private, because the stamp is an
    /// implementation detail. [`ProbeCache::entries`] is the public view.
    fn records(&self) -> Vec<ProbeEntry> {
        let Ok(bytes) = std::fs::read(self.path()) else {
            return Vec::new();
        };
        let Ok(file) = serde_json::from_slice::<CacheFile>(&bytes) else {
            return Vec::new();
        };
        if file.version != CACHE_VERSION {
            return Vec::new();
        }
        file.entries
    }

    /// Drop every entry. Used by tests and by an operator-facing reset; not by the re-probe
    /// triggers, which are per-key.
    pub fn clear(&self) -> io::Result<()> {
        self.write(&[])
    }

    /// Replace the file with `entries`, atomically.
    fn write(&self, entries: &[ProbeEntry]) -> io::Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let file = CacheFile {
            version: CACHE_VERSION,
            entries: entries.to_vec(),
        };
        let body = serde_json::to_vec(&file).map_err(io::Error::other)?;
        let path = self.path();
        let mut tmp = path.clone();
        tmp.set_extension(format!("json.{}.{}.tmp", std::process::id(), next_seq()));
        std::fs::write(&tmp, body)?;
        match std::fs::rename(&tmp, &path) {
            Ok(()) => Ok(()),
            Err(err) => {
                let _ = std::fs::remove_file(&tmp);
                Err(err)
            }
        }
    }
}

/// A per-call counter, combined with the pid to name a temp file uniquely across processes.
fn next_seq() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Name the invalidation reason in the dynmem debug sink, when a session armed one.
///
/// Fail-open, exactly like every other diagnostic in this crate: an unset or unwritable sink is a
/// no-op. The reason is recorded here rather than returned so the call site does not have to
/// thread it into its own logging to make a re-probe explainable.
fn debug_reason(key: &ProbeKey, reason: InvalidateReason) {
    let sink = crate::debug::sink();
    crate::debug::emit(
        sink.as_deref(),
        &format!(
            "[hunch-probe] invalidate reason={} backend={} model={} version={}",
            reason.as_str(),
            key.backend_url,
            key.model,
            key.hunch_version.as_deref().unwrap_or("unknown")
        ),
    );
}

/// Resolve the cache **root** purely — the testable core of [`ProbeCache::from_env`].
///
/// `config_dir` is the explicit `JACK_CONFIG_DIR` and `home` the user's home directory. This is the
/// [`crate::judge_capture`]`::capture_path_from` shape: the config home comes from
/// `jack_config::resolve_config_home`, so `$JACK_CONFIG_DIR` wins and `$HOME/.jack` is the
/// fallback. `None` only when there is no home to fall back to.
#[must_use]
pub fn cache_root_from(config_dir: Option<&str>, home: Option<&Path>) -> Option<PathBuf> {
    let home = home?;
    let config_home = jack_config::resolve_config_home(config_dir, home);
    Some(config_home.join(CACHE_DIR_NAME))
}

/// What [`cached_or_probe`] found.
///
/// The distinction between [`ProbeLookup::Cached`], [`ProbeLookup::Probed`], and the two non-answers
/// is the operator's evidence that the cache is working: a second turn on the same key must be
/// `Cached` and must not spawn.
#[derive(Debug, Clone, PartialEq)]
pub enum ProbeLookup {
    /// A cached result. No child was spawned.
    Cached(ProbeResult),
    /// A fresh probe answered, and it was written to the cache.
    Probed(ProbeResult),
    /// This Hunch has no `probe`. The cache was left untouched.
    Unsupported(Unsupported),
    /// The probe ran and produced nothing usable. The cache was left untouched.
    Failed(String),
}

impl ProbeLookup {
    /// The result, whether it came from the cache or a fresh probe.
    #[must_use]
    pub fn result(&self) -> Option<&ProbeResult> {
        match self {
            Self::Cached(result) | Self::Probed(result) => Some(result),
            Self::Unsupported(_) | Self::Failed(_) => None,
        }
    }

    /// The one-line shape for a debug sink.
    #[must_use]
    pub fn tag(&self) -> String {
        match self {
            Self::Cached(_) => "cached".to_string(),
            Self::Probed(_) => "probed".to_string(),
            Self::Unsupported(why) => format!("unsupported: {}", why.reason()),
            Self::Failed(err) => format!("failed: {err}"),
        }
    }
}

/// The seam's front door: answer `request` from `cache`, or ask `probe` and remember the answer.
///
/// This is the whole protocol #562 asks for — "probe once per `(backend_url, model,
/// hunch_version)`, cache the result" — in one call, so a call site added later needs no knowledge
/// of the cache's layout, its atomic write, or the unsupported/failed distinction. A store that
/// fails to write is ignored: the answer is still returned, and the next turn probes again.
pub fn cached_or_probe(
    cache: &ProbeCache,
    probe: &dyn ProbeChild,
    request: &ProbeRequest,
) -> ProbeLookup {
    if let Some(result) = cache.get(&request.key) {
        return ProbeLookup::Cached(result);
    }
    match probe.probe(request) {
        ProbeOutcome::Ok(result) => {
            let _ = cache.store(&request.key, &result);
            ProbeLookup::Probed(result)
        }
        ProbeOutcome::Unsupported(why) => ProbeLookup::Unsupported(why),
        ProbeOutcome::Failed(err) => ProbeLookup::Failed(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A scratch cache root, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "jack-hunch-probe-{tag}-{}-{}",
                std::process::id(),
                next_seq()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn cache(&self) -> ProbeCache {
            ProbeCache::new(self.0.join(CACHE_DIR_NAME))
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn key() -> ProbeKey {
        ProbeKey::new("http://127.0.0.1:8000", "gemma-3-27b", Some("2.3.0".into()))
    }

    fn result() -> ProbeResult {
        ProbeResult::new(
            true,
            false,
            false,
            Some(5),
            Some("http://127.0.0.1:8000/v1/chat/completions".into()),
        )
    }

    /// A [`ProbeChild`] that answers from a canned outcome and counts its calls.
    struct FakeProbe {
        outcome: ProbeOutcome,
        calls: std::sync::atomic::AtomicUsize,
    }

    impl FakeProbe {
        fn new(outcome: ProbeOutcome) -> Self {
            Self {
                outcome,
                calls: std::sync::atomic::AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    impl ProbeChild for FakeProbe {
        fn probe(&self, _request: &ProbeRequest) -> ProbeOutcome {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.outcome.clone()
        }
    }

    #[test]
    fn a_result_round_trips_through_the_cache() {
        let scratch = Scratch::new("round-trip");
        let cache = scratch.cache();
        let stored = result();
        cache.store(&key(), &stored).expect("store");
        let read = cache.get(&key()).expect("a stored result must be readable");
        assert_eq!(read, stored);
        assert!(cache.path().is_file(), "the cache file must exist on disk");
    }

    #[test]
    fn a_result_whose_raw_is_null_still_stores() {
        // `#[serde(flatten)]` needs a map; a hand-built `raw: Value::Null` would otherwise make
        // every write fail and the cache would look broken rather than empty.
        let scratch = Scratch::new("raw-null");
        let cache = scratch.cache();
        let mut odd = result();
        odd.raw = Value::Null;
        cache
            .store(&key(), &odd)
            .expect("a null raw must not fail the write");
        let read = cache.get(&key()).expect("readable");
        assert_eq!(read.raw, json!({}), "a null raw becomes an empty map");
        assert_eq!(read.logprobs, odd.logprobs);
    }

    #[test]
    fn changing_the_backend_url_is_a_miss() {
        let scratch = Scratch::new("key-url");
        let cache = scratch.cache();
        cache.store(&key(), &result()).expect("store");
        let other = ProbeKey::new("http://127.0.0.1:9000", "gemma-3-27b", Some("2.3.0".into()));
        assert!(
            cache.get(&other).is_none(),
            "a different backend_url must miss"
        );
    }

    #[test]
    fn changing_the_model_is_a_miss() {
        let scratch = Scratch::new("key-model");
        let cache = scratch.cache();
        cache.store(&key(), &result()).expect("store");
        let other = ProbeKey::new("http://127.0.0.1:8000", "qwen3-32b", Some("2.3.0".into()));
        assert!(cache.get(&other).is_none(), "a different model must miss");
    }

    #[test]
    fn changing_the_hunch_version_is_a_miss() {
        let scratch = Scratch::new("key-version");
        let cache = scratch.cache();
        cache.store(&key(), &result()).expect("store");
        for other in [
            ProbeKey::new("http://127.0.0.1:8000", "gemma-3-27b", Some("2.2.0".into())),
            ProbeKey::new("http://127.0.0.1:8000", "gemma-3-27b", None),
        ] {
            assert!(
                cache.get(&other).is_none(),
                "hunch_version is part of the key: {other:?}"
            );
        }
    }

    #[test]
    fn a_cosmetic_url_trailing_slash_is_the_same_key() {
        let scratch = Scratch::new("key-slash");
        let cache = scratch.cache();
        cache.store(&key(), &result()).expect("store");
        let padded = ProbeKey::new(
            " http://127.0.0.1:8000/ ",
            "gemma-3-27b",
            Some("2.3.0".into()),
        );
        assert!(
            cache.get(&padded).is_some(),
            "normalisation is cosmetic only"
        );
    }

    #[test]
    fn a_corrupt_cache_degrades_to_a_miss_and_never_panics() {
        let scratch = Scratch::new("corrupt");
        let cache = scratch.cache();
        std::fs::create_dir_all(cache.root()).expect("root");
        std::fs::write(cache.path(), b"{not json at all").expect("write garbage");

        assert!(cache.get(&key()).is_none(), "a corrupt file is a miss");
        // The recovery path must also be safe: storing over a corrupt file rewrites it cleanly.
        cache.store(&key(), &result()).expect("store over corrupt");
        assert_eq!(cache.get(&key()), Some(result()));
    }

    #[test]
    fn a_foreign_cache_version_is_a_miss() {
        let scratch = Scratch::new("version");
        let cache = scratch.cache();
        std::fs::create_dir_all(cache.root()).expect("root");
        std::fs::write(
            cache.path(),
            json!({"version": 99, "entries": []}).to_string(),
        )
        .expect("write");
        assert!(
            cache.get(&key()).is_none(),
            "an unknown schema version must miss rather than mis-parse"
        );
    }

    #[test]
    fn an_unwritable_cache_root_degrades_to_a_miss_and_never_panics() {
        let scratch = Scratch::new("unwritable");
        // A FILE where the directory should be: `create_dir_all` fails for every user, including
        // root, so the failure is real rather than permission-dependent.
        std::fs::create_dir_all(&scratch.0).expect("scratch");
        let blocker = scratch.0.join("blocked");
        std::fs::write(&blocker, b"not a directory").expect("blocker");
        let cache = ProbeCache::new(blocker.join(CACHE_DIR_NAME));

        assert!(cache.get(&key()).is_none(), "an unreadable root is a miss");
        assert!(
            cache.store(&key(), &result()).is_err(),
            "the write reports its failure to the caller"
        );
        assert!(
            !cache.invalidate(&key(), InvalidateReason::OffLabel),
            "invalidate on a broken cache removes nothing and does not panic"
        );
        assert!(cache.get(&key()).is_none());
    }

    #[test]
    fn the_cache_root_follows_the_config_home_precedent() {
        // `/home/u` is the publish gate's accepted-by-construction synthetic home: a test home,
        // not a real one. A named home (`/home/tester`) reads as somebody's actual machine and the
        // content scan reds it (p9769 publish-surface). Keep the placeholder.
        let home = Path::new("/home/u");
        assert_eq!(
            cache_root_from(None, Some(home)),
            Some(PathBuf::from("/home/u/.jack").join(CACHE_DIR_NAME)),
            "no JACK_CONFIG_DIR: $HOME/.jack"
        );
        assert_eq!(
            cache_root_from(Some("/scratch/home"), Some(home)),
            Some(PathBuf::from("/scratch/home").join(CACHE_DIR_NAME)),
            "JACK_CONFIG_DIR wins over $HOME"
        );
        assert_eq!(
            cache_root_from(Some("   "), Some(home)),
            Some(PathBuf::from("/home/u/.jack").join(CACHE_DIR_NAME)),
            "an empty JACK_CONFIG_DIR is not a path"
        );
        assert_eq!(cache_root_from(None, None), None, "no home, no cache");
    }

    #[test]
    fn no_child_is_reported_as_unsupported_and_does_not_write_the_cache() {
        let scratch = Scratch::new("no-child");
        let cache = scratch.cache();
        let request = ProbeRequest::new(key(), None);
        let lookup = cached_or_probe(&cache, &NoProbeChild, &request);
        assert_eq!(
            lookup,
            ProbeLookup::Unsupported(Unsupported::NoChild),
            "a missing child is an unsupported probe, never a failure"
        );
        assert!(lookup.result().is_none());
        assert!(
            cache.get(&key()).is_none(),
            "an unsupported probe must leave the cache untouched"
        );
    }

    #[test]
    fn a_child_without_the_probe_subcommand_is_unsupported_not_failed() {
        let scratch = Scratch::new("unsupported");
        let cache = scratch.cache();
        let fake = FakeProbe::new(ProbeOutcome::Unsupported(Unsupported::NoProbeSubcommand {
            code: Some(2),
            detail: "hunch: error: argument command: invalid choice: 'probe'".into(),
        }));
        let lookup = cached_or_probe(&cache, &fake, &ProbeRequest::new(key(), None));
        assert!(
            matches!(lookup, ProbeLookup::Unsupported(_)),
            "a Hunch with no probe subcommand (every release through v2.2.0): {lookup:?}"
        );
        assert!(lookup.tag().starts_with("unsupported:"));
        assert!(cache.get(&key()).is_none());
        assert_eq!(fake.calls(), 1);
    }

    #[test]
    fn a_fresh_probe_is_cached_so_the_second_call_does_not_spawn() {
        let scratch = Scratch::new("probe-once");
        let cache = scratch.cache();
        let fake = FakeProbe::new(ProbeOutcome::Ok(result()));
        let request = ProbeRequest::new(key(), None);

        let first = cached_or_probe(&cache, &fake, &request);
        assert_eq!(first, ProbeLookup::Probed(result()));
        let second = cached_or_probe(&cache, &fake, &request);
        assert_eq!(
            second,
            ProbeLookup::Cached(result()),
            "the second turn on the same key must come from the cache"
        );
        assert_eq!(fake.calls(), 1, "the child is spawned exactly once");
    }

    #[test]
    fn a_probe_that_does_not_match_the_key_from_the_cache_is_not_mixed_up() {
        let scratch = Scratch::new("probe-other");
        let cache = scratch.cache();
        cache.store(&key(), &result()).expect("seed");
        let fake = FakeProbe::new(ProbeOutcome::Ok(ProbeResult::new(
            false, false, true, None, None,
        )));
        let other = ProbeRequest::new(
            ProbeKey::new("http://127.0.0.1:8000", "qwen3-32b", Some("2.3.0".into())),
            None,
        );
        let lookup = cached_or_probe(&cache, &fake, &other);
        assert_eq!(
            lookup,
            ProbeLookup::Probed(ProbeResult::new(false, false, true, None, None))
        );
        assert_eq!(
            cache.get(&key()),
            Some(result()),
            "the original key keeps its own answer"
        );
        assert_eq!(cache.entries().len(), 2, "two distinct keys, two entries");
    }

    #[test]
    fn a_failed_probe_does_not_write_the_cache() {
        let scratch = Scratch::new("failed");
        let cache = scratch.cache();
        let fake = FakeProbe::new(ProbeOutcome::Failed("exit 1".into()));
        let lookup = cached_or_probe(&cache, &fake, &ProbeRequest::new(key(), None));
        assert!(matches!(lookup, ProbeLookup::Failed(_)), "got {lookup:?}");
        assert!(cache.get(&key()).is_none());
    }

    #[test]
    fn every_invalidation_reason_clears_the_entry() {
        let reasons = InvalidateReason::all();
        assert_eq!(reasons.len(), 3, "the three #562 re-probe triggers");
        for reason in reasons {
            let scratch = Scratch::new(&format!("invalidate-{}", reason.as_str()));
            let cache = scratch.cache();
            cache.store(&key(), &result()).expect("seed");
            assert!(cache.get(&key()).is_some(), "seeded for {reason}");
            assert!(
                cache.invalidate(&key(), reason),
                "{reason} must report that it removed something"
            );
            assert!(
                cache.get(&key()).is_none(),
                "{reason} must clear the entry so the next turn re-probes"
            );
            assert!(
                !cache.invalidate(&key(), reason),
                "{reason} on an already-cleared key removes nothing"
            );
        }
    }

    #[test]
    fn invalidation_leaves_other_keys_alone() {
        let scratch = Scratch::new("invalidate-scope");
        let cache = scratch.cache();
        let other = ProbeKey::new("http://127.0.0.1:8000", "qwen3-32b", Some("2.3.0".into()));
        cache.store(&key(), &result()).expect("seed");
        cache
            .store(&other, &ProbeResult::new(false, false, true, None, None))
            .expect("seed other");
        assert!(cache.invalidate(&key(), InvalidateReason::Http400NamesField));
        assert!(cache.get(&key()).is_none());
        assert!(
            cache.get(&other).is_some(),
            "invalidation is per-key, not a flush"
        );
    }

    #[test]
    fn a_future_payload_missing_a_field_still_parses() {
        // A v2.4.0 that drops `constraint_honoured`, or a provider that reports only logprobs.
        let payload = json!({"logprobs": true, "max_top_logprobs": 5});
        let parsed: ProbeResult =
            serde_json::from_value(payload).expect("a missing field must parse");
        assert!(parsed.logprobs);
        assert!(
            !parsed.constraint_honoured,
            "an absent flag defaults to false"
        );
        assert_eq!(parsed.max_top_logprobs, Some(5));
        assert_eq!(parsed.chat_url, None);
    }

    #[test]
    fn a_payload_carrying_an_unknown_field_keeps_it_in_raw() {
        // Parsed the way a probe answer is parsed (through the tolerant reader), so the known field
        // is also REMOVED from raw instead of being emitted twice.
        let payload = json!({
            "capabilities": {"logprobs": true},
            "thinking_budget": "unsupported",
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("readable");
        assert!(parsed.logprobs);
        assert_eq!(
            parsed.raw["thinking_budget"], "unsupported",
            "a field this version does not name is preserved, not rejected"
        );
        assert!(
            parsed.raw.get("logprobs").is_none(),
            "a named field is not duplicated into raw"
        );
        // And it survives a cache round trip, so an older Jack does not drop a newer Hunch's field.
        let scratch = Scratch::new("unknown-field");
        let cache = scratch.cache();
        cache.store(&key(), &parsed).expect("store");
        assert_eq!(cache.get(&key()), Some(parsed));
    }

    #[test]
    fn an_empty_answer_from_a_probe_capable_child_is_a_failure() {
        // Exit 0 with no JSON is a Hunch that claims success and produced nothing: broken, not
        // "cannot be probed". Reporting it as Unsupported would hide a real fault.
        let output = Output {
            status: std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("exit 0")
                .output()
                .expect("sh")
                .status,
            stdout: Vec::new(),
            stderr: b"usage: hunch {judge}".to_vec(),
        };
        assert!(
            matches!(classify(&output), ProbeOutcome::Failed(_)),
            "exit 0 with no output is a failure, not an unsupported verdict"
        );
    }

    #[test]
    fn an_out_of_range_number_is_salvaged_rather_than_failing_the_probe() {
        let payload = json!({
            "capabilities": {"logprobs": true},
            "max_top_logprobs": 1000,
            "extra_note": "wide",
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("an object is always readable");
        assert!(parsed.logprobs);
        assert_eq!(
            parsed.max_top_logprobs, None,
            "a value out of u8 range is dropped, not used to fail the parse"
        );
        assert_eq!(
            parsed.raw.get("max_top_logprobs"),
            None,
            "a named key is never duplicated into raw (a duplicate key makes the entry unreadable)"
        );
        assert_eq!(
            parsed.raw["extra_note"], "wide",
            "an unknown key is still preserved"
        );
    }

    #[test]
    fn a_parsed_result_round_trips_through_json_without_duplicate_keys() {
        // The flatten contract: every named field is top-level exactly once, and `raw` holds only
        // the extras. A duplicate key here would make the cache entry unreadable — a write that
        // silently never lands.
        let payload = json!({
            "capabilities": {
                "logprobs": true,
                "constraint_enforced": false,
                "thinks_first": false,
            },
            "max_top_logprobs": 5,
            "chat_url": "http://x/v1/chat/completions",
            "extra_note": "extra",
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("readable");
        let written = serde_json::to_value(&parsed).expect("serialisable");
        let object = written.as_object().expect("an object");
        // Five named fields, plus two extras: `extra_note` and `capabilities`. The probe's nested
        // `capabilities` object is NOT a named field of this struct (only the three booleans it
        // carries are), so it is preserved verbatim in `raw` and written back inline — which is the
        // forward-compatibility behaviour we want: a future Hunch adding a capability keeps it.
        assert_eq!(
            object.len(),
            7,
            "five named fields plus two extras, no duplicates: {written}"
        );
        assert_eq!(object["extra_note"], "extra");
        assert_eq!(
            object["capabilities"]["constraint_enforced"], false,
            "the nested capabilities object survives verbatim"
        );
        let reread: ProbeResult = serde_json::from_value(written).expect("round trip");
        assert_eq!(reread, parsed);
    }

    #[test]
    fn a_nested_capabilities_payload_is_read_into_the_three_booleans() {
        // One of the two shapes from_json_object accepts (see the module header: no Hunch emits
        // either one yet). This is row (c) — logprobs, but the constraint is not honoured — which
        // is the case that matters most: reading these as three falses would make row (c)
        // unselectable and send every OpenRouter backend to row (e), Hunch off.
        let payload = json!({
            "schema": "hunch.probe/1",
            "backend_url": "https://openrouter.ai/api/v1",
            "chat_url": "https://openrouter.ai/api/v1/chat/completions",
            "model": "google/gemma-4-31b",
            "max_top_logprobs": 20,
            "capabilities": {
                "constraint_enforced": false,
                "structured_outputs_refused": true,
                "logprobs": true,
                "label_mass": 0.98,
                "thinks_first": false,
                "votes_answer": null,
            },
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("the payload is readable");
        assert!(parsed.logprobs, "logprobs must come from capabilities");
        assert!(
            !parsed.constraint_honoured,
            "a refused constraint is read as not honoured, not as unmeasured"
        );
        assert!(
            !parsed.thinks_only,
            "thinks_first maps to thinks_only with the same polarity"
        );
        assert_eq!(parsed.max_top_logprobs, Some(20));
        assert_eq!(
            parsed.chat_url.as_deref(),
            Some("https://openrouter.ai/api/v1/chat/completions")
        );
    }

    #[test]
    fn a_flat_capability_payload_is_read_the_same_way() {
        // The other accepted shape, and the one this struct originally assumed. It must keep
        // working: tolerance for an unestablished wire shape is only useful if BOTH guesses read.
        let payload = json!({
            "logprobs": true,
            "constraint_honoured": true,
            "thinks_only": true,
            "max_top_logprobs": 5,
            "chat_url": "http://x/v1/chat/completions",
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("readable");
        assert!(parsed.logprobs);
        assert!(parsed.constraint_honoured);
        assert!(parsed.thinks_only);
        assert_eq!(parsed.max_top_logprobs, Some(5));
    }

    /// The accessors the wiring reads: `mode`, `hunch_version`, and the `env` the probe returned.
    ///
    /// The payload below is the real `hunch.probe/1` shape (`hunch/probe.py` v2.3.0 returns
    /// exactly these keys), so this pins the contract the spawn depends on.
    #[test]
    fn the_probe_mode_and_env_are_read_from_the_real_payload() {
        let payload = json!({
            "schema": "hunch.probe/1",
            "hunch_version": "2.3.0",
            "backend_url": "https://openrouter.ai/api/v1",
            "chat_url": "https://openrouter.ai/api/v1/chat/completions",
            "model": "google/gemma-4-31b",
            "mode": "one_token",
            "constrained": false,
            "max_top_logprobs": 20,
            "env": {
                "HUNCH_MODE": "one_token",
                "HUNCH_CONSTRAINED": "0",
                "HUNCH_MAX_TOP_LOGPROBS": "20",
                "HUNCH_EXTRA_BODY": "{\"provider\":{\"require_parameters\":true}}",
            },
            "capabilities": {
                "constraint_enforced": false,
                "logprobs": true,
                "thinks_first": false,
            },
            "calls": 3,
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("readable");
        assert_eq!(parsed.mode(), Some("one_token"));
        assert_eq!(parsed.hunch_version(), Some("2.3.0"));
        assert!(!parsed.is_unsupported());
        // The three env keys, in order — and `HUNCH_MODE` deliberately dropped, because it travels
        // through the managed config (the zipapp would overwrite an inherited value).
        assert_eq!(
            parsed.env(),
            vec![
                ("HUNCH_CONSTRAINED".to_string(), "0".to_string()),
                ("HUNCH_MAX_TOP_LOGPROBS".to_string(), "20".to_string()),
                (
                    "HUNCH_EXTRA_BODY".to_string(),
                    "{\"provider\":{\"require_parameters\":true}}".to_string()
                ),
            ],
            "exactly the env the probe returned, minus HUNCH_MODE"
        );
        assert!(
            parsed.env().iter().all(|(name, _)| name != "HUNCH_MODE"),
            "HUNCH_MODE must never ride the environment"
        );
    }

    /// `mode: "unsupported"` is the visible-off signal, and a payload without an `env` yields none
    /// rather than an invented one.
    #[test]
    fn an_unsupported_probe_is_visibly_off_and_carries_no_env() {
        let payload = json!({
            "schema": "hunch.probe/1",
            "hunch_version": "2.3.0",
            "mode": "unsupported",
            "capabilities": {"logprobs": false, "constraint_enforced": false, "thinks_first": false},
            "reason": "no logprobs, and a plain reply did not name the right label",
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("readable");
        assert!(parsed.is_unsupported(), "row (e) must be visible");
        assert!(parsed.env().is_empty(), "an unsupported probe sets nothing");
        // A payload with no `mode` at all is not "unsupported": it is simply not a selection.
        let silent = ProbeResult::from_json_object(&json!({"logprobs": true})).expect("readable");
        assert_eq!(silent.mode(), None);
        assert!(!silent.is_unsupported());
        assert!(silent.env().is_empty());
    }

    #[test]
    fn a_thinking_model_is_read_as_thinks_only() {
        // The other direction, so the mapping cannot pass by always yielding `false`.
        let payload = json!({
            "capabilities": {
                "constraint_enforced": true,
                "logprobs": true,
                "thinks_first": true,
            },
            "max_top_logprobs": 5,
            "chat_url": "http://x/v1/chat/completions",
        });
        let parsed = ProbeResult::from_json_object(&payload).expect("readable");
        assert!(parsed.logprobs);
        assert!(
            parsed.constraint_honoured,
            "an enforced constraint is honoured"
        );
        assert!(parsed.thinks_only, "thinks_first true must map to true");
    }

    #[test]
    fn a_payload_without_capabilities_reads_as_all_false_rather_than_failing() {
        // A Hunch whose shape we do not know must still yield a usable, all-default result. It is
        // the caller's job to treat three falses as "decide nothing", not as measurements.
        let parsed = ProbeResult::from_json_object(&json!({"schema": "hunch.probe/1"}))
            .expect("an object with no capabilities is still readable");
        assert!(!parsed.logprobs);
        assert!(!parsed.constraint_honoured);
        assert!(!parsed.thinks_only);
        assert_eq!(parsed.max_top_logprobs, None);
        assert_eq!(parsed.chat_url, None);
    }

    #[test]
    fn a_non_object_payload_is_rejected_by_the_tolerant_reader() {
        assert!(ProbeResult::from_json_object(&json!([1, 2, 3])).is_none());
        assert!(ProbeResult::from_json_object(&json!("ok")).is_none());
    }

    /// A scratch executable that runs `script` under `/bin/sh`.
    #[cfg(unix)]
    fn scratch_child(scratch: &Scratch, name: &str, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&scratch.0).expect("scratch");
        let path = scratch.0.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).expect("write child");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod child");
        path
    }

    #[test]
    #[cfg(unix)]
    fn a_child_that_answers_probe_json_is_read_from_stdout() {
        let scratch = Scratch::new("spawn-ok");
        let child = scratch_child(
            &scratch,
            "hunch-ok",
            r#"echo '{"schema":"hunch.probe/1","capabilities":{"logprobs":true,"constraint_enforced":false,"thinks_first":false},"max_top_logprobs":5,"chat_url":"http://x/v1/chat/completions"}'"#,
        );
        let cache = scratch.cache();
        let request = ProbeRequest::new(key(), Some(child));
        let lookup = cached_or_probe(&cache, &CommandProbe, &request);
        let result = lookup
            .result()
            .unwrap_or_else(|| panic!("expected a parsed result, got {}", lookup.tag()));
        assert!(result.logprobs);
        assert!(!result.constraint_honoured);
        assert_eq!(result.max_top_logprobs, Some(5));
        assert_eq!(
            result.chat_url.as_deref(),
            Some("http://x/v1/chat/completions")
        );
        assert!(
            cache.get(&key()).is_some(),
            "a successful probe was written to the cache"
        );
    }

    #[test]
    #[cfg(unix)]
    fn the_child_is_given_probe_json_and_the_callers_environment() {
        let scratch = Scratch::new("spawn-args");
        // The child echoes its args and one env var back as a probe result, so the test reads what
        // the seam actually passed rather than trusting it.
        let child = scratch_child(
            &scratch,
            "hunch-args",
            r#"printf '{"logprobs":false,"chat_url":"%s %s","extra":"%s"}' "$*" "${HUNCH_MAX_TOP_LOGPROBS:-unset}""#,
        );
        let mut request = ProbeRequest::new(key(), Some(child));
        request
            .extra_env
            .push(("HUNCH_MAX_TOP_LOGPROBS".to_string(), "5".to_string()));
        let outcome = CommandProbe.probe(&request);
        let result = outcome
            .result()
            .unwrap_or_else(|| panic!("expected a result, got {outcome:?}"));
        assert_eq!(
            result.chat_url.as_deref(),
            Some("probe --json 5"),
            "the child must be spawned with exactly `probe --json`, plus the caller's env"
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_v220_child_reports_unsupported_cleanly() {
        let scratch = Scratch::new("spawn-unsupported");
        // The shape `argparse` produces when the subcommand does not exist.
        let child = scratch_child(
            &scratch,
            "hunch-2.2.0",
            r#"echo "usage: hunch [-h] {judge,qualify} ..." >&2
echo "hunch: error: argument command: invalid choice: 'probe' (choose from 'judge', 'qualify')" >&2
exit 2"#,
        );
        let cache = scratch.cache();
        let request = ProbeRequest::new(key(), Some(child));
        let lookup = cached_or_probe(&cache, &CommandProbe, &request);
        match &lookup {
            ProbeLookup::Unsupported(Unsupported::NoProbeSubcommand { code, detail }) => {
                assert_eq!(*code, Some(2));
                assert!(
                    detail.contains("invalid choice"),
                    "the child's own diagnostic is kept: {detail}"
                );
            }
            other => panic!("a probe-less Hunch must be Unsupported, got {other:?}"),
        }
        assert!(
            cache.get(&key()).is_none(),
            "an unsupported probe writes nothing"
        );
    }

    #[test]
    #[cfg(unix)]
    fn a_child_that_breaks_while_probing_is_a_failure_not_an_unsupported() {
        let scratch = Scratch::new("spawn-broken");
        // No `probe` in the diagnostic: this child has the subcommand and it went wrong.
        let child = scratch_child(
            &scratch,
            "hunch-broken",
            "echo 'connection refused' >&2\nexit 1",
        );
        let outcome = CommandProbe.probe(&ProbeRequest::new(key(), Some(child)));
        match outcome {
            ProbeOutcome::Failed(err) => assert!(
                err.contains("connection refused"),
                "the child's stderr reaches the caller: {err}"
            ),
            other => panic!("a broken probe must be Failed, got {other:?}"),
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_child_that_hangs_is_killed_at_the_timeout() {
        let scratch = Scratch::new("spawn-timeout");
        let child = scratch_child(&scratch, "hunch-sleep", "sleep 30");
        let mut request = ProbeRequest::new(key(), Some(child));
        request.timeout_ms = 100;
        let started = Instant::now();
        let outcome = CommandProbe.probe(&request);
        let elapsed = started.elapsed();
        assert!(
            matches!(outcome, ProbeOutcome::Failed(_)),
            "a killed probe is a miss: {outcome:?}"
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "the timeout must actually fire, took {elapsed:?}"
        );
    }

    #[test]
    #[cfg(unix)]
    fn an_unspawnable_child_is_unsupported_and_not_a_panic() {
        let scratch = Scratch::new("spawn-missing");
        std::fs::create_dir_all(&scratch.0).expect("scratch");
        let missing = scratch.0.join("no-such-jack-hunch");
        let outcome = CommandProbe.probe(&ProbeRequest::new(key(), Some(missing)));
        assert!(
            matches!(outcome, ProbeOutcome::Unsupported(Unsupported::Spawn(_))),
            "a child that cannot start is unsupported, got {outcome:?}"
        );
    }

    /// `ETXTBSY` is retried, and every other spawn error is not.
    ///
    /// The positive half is the one that matters: a busy binary is what an installer rewriting the
    /// zipapp produces, and it must not be mistaken for "this release has no probe" — that
    /// conclusion is cached and resolves the transport once, so a momentary race would silently
    /// disable Hunch for the session. The negative half is the control: retrying a *permanent*
    /// error would only make a genuine unsupported answer slower.
    #[test]
    #[cfg(unix)]
    fn a_transient_busy_binary_is_retried_but_a_permanent_error_is_not() {
        let scratch = Scratch::new("spawn-busy");
        std::fs::create_dir_all(&scratch.0).expect("scratch");

        // Hold a write descriptor on the script so `exec` fails with ETXTBSY, exactly as an
        // in-flight installer or a sibling thread's `fork` would.
        let busy = scratch_child(&scratch, "hunch-busy", "echo ok");
        let mut command = Command::new(&busy);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        let holder = std::fs::OpenOptions::new()
            .write(true)
            .open(&busy)
            .expect("open the child for writing");
        let started = Instant::now();
        let busy_result = spawn_with_busy_retry(&mut command);
        let waited = started.elapsed();
        drop(holder);

        match busy_result {
            // The expected arm: the descriptor stayed open, the retries elapsed, and the error is
            // still reported rather than spun on forever.
            Err(err) => assert_eq!(
                err.raw_os_error(),
                Some(26),
                "a busy binary must surface as ETXTBSY, not be rewritten: {err}"
            ),
            // Some kernels allow exec despite the writer. Then the retry simply never fired, which
            // is also a correct outcome — assert only that it did not hang.
            Ok(mut child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        assert!(
            waited < Duration::from_secs(2),
            "the retry budget is bounded, took {waited:?}"
        );

        // The control: a missing binary is a permanent answer. It must come back at once, not after
        // the retry budget — if the retry keyed on "any spawn error" this would take ~35 ms.
        let missing = scratch.0.join("no-such-binary");
        let mut absent = Command::new(&missing);
        absent
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let started = Instant::now();
        let err = spawn_with_busy_retry(&mut absent).expect_err("no such binary cannot spawn");
        assert_ne!(
            err.raw_os_error(),
            Some(26),
            "a missing binary is ENOENT, which is not retried"
        );
        assert!(
            started.elapsed() < Duration::from_millis(20),
            "a permanent error must not wait out the busy-retry budget"
        );
    }

    #[test]
    fn a_real_v210_help_banner_is_unsupported() {
        // The exact shape the bundled v2.1.0 archive produces: exit 2, empty stdout, its shipped
        // modes on stderr, and NO occurrence of the word `probe` (the inner parser absorbs it).
        let output = Output {
            status: std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("exit 2")
                .output()
                .expect("sh")
                .status,
            stdout: Vec::new(),
            stderr: b"Hunch v2.1.0 zipapp entry point.\n\nShipped modes (all offline):\n\n  python3 hunch.pyz mcp | judge | selftest | qualify\n".to_vec(),
        };
        match classify(&output) {
            ProbeOutcome::Unsupported(Unsupported::NoProbeSubcommand { code, .. }) => {
                assert_eq!(code, Some(2));
            }
            other => panic!("a v2.1.0 help banner must be Unsupported, got {other:?}"),
        }
    }

    #[test]
    fn a_json_error_envelope_is_a_failure_not_an_all_false_result() {
        // v2.3.0's `probe --json` prints a failed probe as a JSON error object on STDOUT and exits
        // 2 (`hunch/probe.py:199-201`). It is a valid JSON object, so a bare parse accepts it and
        // every named field defaults to `false` — a failed probe reported as a confident
        // measurement, which is the one wrong answer this module exists to prevent.
        let output = Output {
            status: std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("exit 2")
                .output()
                .expect("sh")
                .status,
            stdout: br#"{"error":{"code":"backend","message":"connection refused"}}"#.to_vec(),
            stderr: Vec::new(),
        };
        match classify(&output) {
            ProbeOutcome::Failed(msg) => {
                assert!(
                    msg.contains("connection refused"),
                    "the reason survives: {msg}"
                );
                assert!(msg.contains("backend"), "the code survives: {msg}");
            }
            other => panic!("a JSON error envelope must be Failed, got {other:?}"),
        }
    }

    #[test]
    fn a_failed_probe_that_printed_to_stdout_is_not_filed_as_no_probe() {
        // The other half of the same bug: once Hunch HAS `probe`, exit 2 also means "the probe
        // failed", so exit 2 + non-empty stderr is no longer sufficient evidence that the
        // subcommand is missing. Only an empty stdout is. Without this the caller keeps its static
        // defaults forever and never retries — a fault hidden behind the no-probe answer.
        let output = Output {
            status: std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg("exit 2")
                .output()
                .expect("sh")
                .status,
            stdout: b"probe failed: connection refused\n".to_vec(),
            stderr: b"some diagnostic\n".to_vec(),
        };
        assert!(
            matches!(classify(&output), ProbeOutcome::Failed(_)),
            "a probe-capable Hunch that failed must stay Failed, so it is retried"
        );
    }

    #[test]
    fn a_probe_that_died_on_a_signal_is_not_unsupported() {
        // A killed child has no exit code; only an exit 2 counts as "no such subcommand".
        let status = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("kill -9 $$")
            .output()
            .expect("sh")
            .status;
        let output = Output {
            status,
            stdout: Vec::new(),
            stderr: b"some diagnostic".to_vec(),
        };
        assert!(
            matches!(classify(&output), ProbeOutcome::Failed(_)),
            "a signal death is a failure, not an unsupported probe"
        );
    }

    #[test]
    fn the_cache_evicts_the_oldest_entry_beyond_the_cap() {
        let scratch = Scratch::new("cap");
        let cache = scratch.cache();
        for i in 0..=MAX_ENTRIES {
            let key = ProbeKey::new(
                format!("http://127.0.0.1:80{i}"),
                "m".to_string(),
                Some("2.3.0".into()),
            );
            cache.store(&key, &result()).expect("store");
        }
        assert_eq!(
            cache.entries().len(),
            MAX_ENTRIES,
            "the cap is a hard ceiling"
        );
        let oldest = ProbeKey::new(
            "http://127.0.0.1:800",
            "m".to_string(),
            Some("2.3.0".into()),
        );
        assert!(
            cache.get(&oldest).is_none(),
            "the oldest entry is the one evicted"
        );
    }

    #[test]
    fn clearing_removes_every_entry() {
        let scratch = Scratch::new("clear");
        let cache = scratch.cache();
        cache.store(&key(), &result()).expect("store");
        cache.clear().expect("clear");
        assert!(cache.entries().is_empty());
        assert!(cache.get(&key()).is_none());
    }
}
