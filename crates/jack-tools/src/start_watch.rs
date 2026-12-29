//! The one bound on a **slow start**, and the two switches that end it (#1053).
//!
//! A start is a stretch of work whose length nobody controls: an `npm` download, a child that has
//! to reach its handshake. Both places that start the bundled browser helper — the `WebSearch`
//! tool and the built-in `mcp__squire__*` server — need the same three answers, and before this
//! module each had its own:
//!
//! 1. how long the whole thing may take before the CALL fails, while the work itself carries on;
//! 2. what the operator is told while it is still going (nothing, if the machine is warm);
//! 3. how ctrl+k / Esc reaches it.
//!
//! It lives here, **outside** the `webfetch` feature gate, because the MCP path is in `jack-cli`,
//! which does not enable that feature. One type, one bound: two copies would drift, and the
//! operator would read two different answers about the same download.

use std::time::Duration;

/// How long the whole start may take before the CALL is failed (#1053).
///
/// Above the 56-157 s a cold `npx` install was measured at on the owner's machine, so an ordinary
/// first install still fits inside it, and short enough that a stuck one is not a lost turn.
///
/// The bound is over the START, not the install: at its end the call fails with a sentence naming
/// the number and the way on, and the download is left to finish so a later call finds it. The
/// readiness budget once the child is up is a separate, inner limit.
pub const START_BOUND: Duration = Duration::from_secs(180);

/// After this long a start that is merely slow says so, once (#1053).
pub const SLOW_START_LINE_AT: Duration = Duration::from_secs(10);

/// The environment override for [`START_BOUND`], in milliseconds.
///
/// Tests need a bound shorter than a real download without reaching a registry.
pub const BOUND_MS_ENV: &str = "JACK_SQUIRE_START_BOUND_MS";

/// What the caller can tell the operator about a start, and what can stop it (#1053).
///
/// Owned and cloneable: it is armed at call time (the call's context lives for one call) and read
/// again where the start actually happens.
#[derive(Clone)]
pub struct StartWatch {
    /// One line to the PERSON, in the session's own words channel. The same shape the tool context
    /// carries, so a call can hand its own sink straight over.
    pub notice: Option<crate::OutputSink>,
    /// The turn's cancellation signal: `Some` when ctrl+k/Esc can reach this call.
    pub cancelled: Option<std::sync::Arc<dyn Fn() -> bool + Send + Sync>>,
    /// How long the whole start may take before the call is failed.
    pub bound: Duration,
}

impl Default for StartWatch {
    fn default() -> Self {
        Self {
            notice: None,
            cancelled: None,
            bound: START_BOUND,
        }
    }
}

impl std::fmt::Debug for StartWatch {
    /// The closures make the struct undebug-printable, so the two facts that matter are named
    /// instead: the bound, and whether anything can stop it.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StartWatch")
            .field("bound", &self.bound)
            .field("stoppable", &self.cancelled.is_some())
            .field("told", &self.notice.is_some())
            .finish()
    }
}

impl StartWatch {
    /// Tell the operator one line.
    pub fn say(&self, line: &str) {
        if let Some(notice) = &self.notice {
            notice(line);
        }
    }

    /// Whether the turn has asked this call to stop.
    #[must_use]
    pub fn stopped(&self) -> bool {
        self.cancelled.as_ref().is_some_and(|poll| poll())
    }
}

/// [`START_BOUND`], or the milliseconds in [`BOUND_MS_ENV`].
#[must_use]
pub fn start_bound() -> Duration {
    std::env::var(BOUND_MS_ENV)
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(Duration::from_millis)
        .filter(|bound| !bound.is_zero())
        .unwrap_or(START_BOUND)
}

/// The sentence the model reads when the bound runs out (#1053 point 3).
///
/// It has to be actionable without a second call, so it says the number, that the download keeps
/// running, and the two ways on. `subject` names what did not start, so one sentence serves both
/// paths ("WebSearch", "built-in MCP server `squire`").
#[must_use]
pub fn start_bound_error(subject: &str, bound: Duration) -> String {
    format!(
        "{subject} did not finish starting within {}s. The download continues in the background, \
         so a later call finds it ready. Go on without it, or call again once it has had a few \
         minutes.",
        bound.as_secs()
    )
}

/// The sentence for a start the operator stopped.
#[must_use]
pub fn start_cancelled_error(subject: &str) -> String {
    format!(
        "{subject} stopped starting because the turn was cancelled. The download continues in the \
         background; a later call finds it."
    )
}

/// The sentence a call reads when an EARLIER call is still starting the server (#1057 point 2).
///
/// The bound is spent once, by the call that began the start. A call that arrives while it is still
/// running must not sit through the same bound again: it is told at once, so the lead keeps its turn
/// and tries again later rather than twice waiting three minutes.
#[must_use]
pub fn still_starting_error(subject: &str) -> String {
    format!(
        "{subject} is still starting after an earlier call gave up waiting. Go on without it, or \
         call again once it has had a few minutes."
    )
}

/// The line that ends the silence of a first run (#1053 point 1).
///
/// Said at once, when there is nothing on this machine to reuse: the wait is then a download, and a
/// download nobody announced reads as a hang.
#[must_use]
pub fn first_install_notice(spec: &str) -> String {
    format!(
        "starting the browser helper for the first time: this is a download of several hundred MB \
         ({spec}), and it happens only once"
    )
}

/// The line for a start that is going on but has not finished yet (#1053 point 1).
///
/// Said once, at [`SLOW_START_LINE_AT`], and only when the first-run line was not: a warm machine is
/// already done by then, and a second line about the same wait is noise.
pub const SLOW_START_NOTICE: &str =
    "the browser helper is still starting; the download continues and a later call finds it ready";

/// Whether `.npm/_npx` under `home` has never unpacked the package.
///
/// The notice is owed only to a FIRST run. Cheap and best-effort on purpose — the entry point is
/// what a launch needs (`dist/index.js`), so a half-written folder does not count as installed.
#[must_use]
pub fn never_installed_in(home: &std::path::Path) -> bool {
    let package = std::path::Path::new("@sniffski/squire");
    let Ok(entries) = std::fs::read_dir(home.join(".npm/_npx")) else {
        return true;
    };
    !entries.flatten().any(|dir| {
        dir.path()
            .join("node_modules")
            .join(package)
            .join("dist/index.js")
            .is_file()
    })
}

/// [`never_installed_in`] against this process's own home.
#[must_use]
pub fn never_installed() -> bool {
    match std::env::var_os("HOME") {
        Some(home) => never_installed_in(std::path::Path::new(&home)),
        None => false,
    }
}

/// [`never_installed_in`] under a launch's scoped `HOME`, or the process's when it names none.
#[must_use]
pub fn never_installed_env(env: &std::collections::BTreeMap<String, String>) -> bool {
    match env.get("HOME") {
        Some(home) => never_installed_in(std::path::Path::new(home)),
        None => never_installed(),
    }
}
