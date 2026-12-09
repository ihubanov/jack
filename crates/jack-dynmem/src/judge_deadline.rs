//! #696 item 2 — a **bounded deadline** on every judged decision, so a slow judge cannot hold the
//! call it is judging.
//!
//! # The measured defect
//!
//! On the operator's block the judge tail was the second cost after the serial setup: the worst turn
//! spent **34 s** inside a judgement. The per-call budgets already exist and are generous by
//! design — the stop-confirm call is [`crate::thread_judge::RETIRE_TIMEOUT_MS`]-scale at 30 s, the
//! axis call 20 s, the language guard 10 s — so each was sized for "a slow judge still deserves to
//! answer", and none of them was ever meant as the ceiling for a *turn*. When Hunch is busy those
//! budgets are spent in full, one after another, and the user waits for a verdict that only steers
//! (a stop-axis block, a language redo) rather than producing the answer.
//!
//! # What this does
//!
//! One cap for every judged decision in a session, behind `JACK_JUDGE_DEADLINE_MS`, **default off**.
//! On, each call site asks [`JudgeBudget::for_site`] for its budget instead of passing its own
//! constant, and gets `min` of the two. The cap therefore reaches the transport as the caller's
//! bound, which is where both shipped transports already enforce it: the HTTP arm's
//! `recv_timeout` ([`crate::thread_judge::JudgeTransport`] documentation) and the library child's
//! admission gate plus exchange budget. Nothing here adds a thread; the cap is a smaller number on
//! the same seam that already worked.
//!
//! **Fail-open is unchanged and that is the point.** A capped call that runs out returns `None`,
//! which every site already reads as "no verdict": no stop, no redo, the answer stands. A judge that
//! is too slow to steer is worth nothing, and waiting 34 s for it is worth less than the steer.
//!
//! Off means the pre-#696 numbers exactly — `0` from [`cap_ms_from`], so [`JudgeBudget::for_site`]
//! returns the site's own constant and classification is unchanged.

use std::sync::atomic::{AtomicU64, Ordering};

/// The switch lives in `jack-config` with every other switch name, so there is one source of truth
/// for the environment surface; re-exported here so a caller of this module needs no second import.
pub use jack_config::JUDGE_DEADLINE_KEYS;

/// The cap used when the switch is written as a bare truthy word rather than a number.
///
/// A stray `1` is read as "on", not "1 ms": one millisecond would abort nearly every judgement, and
/// an operator writing a single character means the feature, not a calibrated ceiling. Sits under
/// the language guard's own 10 s budget so a capped session is felt there first — the cheapest site,
/// and the one whose verdict is only a redo.
pub const DEFAULT_JUDGE_DEADLINE_MS: u64 = 5_000;

/// Read the cap from one written value. `0` means **off**.
///
/// The truthiness rule is the usual Jack one (trimmed, case-insensitive, `1`/`true`/`yes`/`on`), and
/// every falsy spelling and every malformed value leave the deadline off, so a typo can never
/// silently start cutting judgements short. Pure, so the rule is tested without racing on process
/// env — the same shape [`crate::judge_deadline::cap_ms_from_env`] wraps.
#[must_use]
pub fn cap_ms_from(value: Option<&str>) -> u64 {
    let Some(raw) = value else { return 0 };
    let value = raw.trim().to_ascii_lowercase();
    match value.as_str() {
        "" | "0" | "false" | "no" | "off" | "disabled" => 0,
        "1" | "true" | "yes" | "on" | "enabled" => DEFAULT_JUDGE_DEADLINE_MS,
        _ => value.parse::<u64>().ok().filter(|ms| *ms > 0).unwrap_or(0),
    }
}

/// Resolve the cap from the process environment, or `0` for off.
///
/// Read per call rather than latched into the process: an environment read is nanoseconds against a
/// judgement that costs milliseconds to seconds, and a `OnceLock` would leave no way for a test in a
/// shared binary to try a second cap. `0` (off) is the answer for every unset and malformed value.
#[must_use]
pub fn cap_ms_from_env() -> u64 {
    cap_ms_from(jack_config::env_first_set(JUDGE_DEADLINE_KEYS).as_deref())
}

/// One site's resolved budget: the milliseconds to actually pass, and the cap that produced them.
///
/// Carried together because the site needs both — the second is what tells it a short call was the
/// cap's doing rather than the judge's, which is the honest way to write the expiry line. The site's
/// own request is kept too, because "was this clamped?" is a comparison against *that*: once clamped
/// `ms` and `cap_ms` are equal, so `ms < cap_ms` would answer no to every clamped site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JudgeBudget {
    /// The bound to pass to [`crate::JudgeTransport::judge`].
    pub ms: u64,
    /// The session's cap, or `0` when the deadline is off.
    pub cap_ms: u64,
    /// What the site asked for before any cap.
    pub site_ms: u64,
}

impl JudgeBudget {
    /// Resolve one site's budget against the process environment.
    #[must_use]
    pub fn from_env(site_default_ms: u64) -> Self {
        Self::for_site(site_default_ms, cap_ms_from_env())
    }

    /// Resolve one site's budget against an explicit cap, so the rule is testable without env.
    ///
    /// `min` rather than "the cap wins": a site already bounded below the cap keeps its own, tighter
    /// number, so turning the deadline on can never *relax* any site.
    #[must_use]
    pub fn for_site(site_default_ms: u64, cap_ms: u64) -> Self {
        if cap_ms == 0 {
            Self {
                ms: site_default_ms,
                cap_ms: 0,
                site_ms: site_default_ms,
            }
        } else {
            Self {
                ms: site_default_ms.min(cap_ms),
                cap_ms,
                site_ms: site_default_ms,
            }
        }
    }

    /// Whether the cap is armed at all.
    #[must_use]
    pub fn is_on(&self) -> bool {
        self.cap_ms > 0
    }

    /// Whether the cap actually tightened this site, rather than the site already sitting under it.
    ///
    /// This is the test for "a call that ran out was cut short", so it must be false for an armed
    /// cap on a tighter site: a 2 s site under a 5 s cap was never going to be cut, and counting its
    /// expiries would make the cap look like it was doing work it never did.
    #[must_use]
    pub fn clamped(&self) -> bool {
        self.is_on() && self.ms < self.site_ms
    }

    /// Record and log one call the cap cut short, and return whether a line was written.
    ///
    /// Called by the site on the one arm that matters — the call returned nothing *and* it had been
    /// clamped *and* it used the whole budget. A call that failed fast under the cap is an ordinary
    /// `unreachable`, not an expiry, and counting it as one would inflate the number the operator
    /// reads to judge whether the cap is set right.
    ///
    /// The line is separate from the `jack-judge` line on purpose: that line's shape is what #661's
    /// readers parse, and the default-off path must not move it by a byte.
    pub fn note_expiry(&self, site: &str) -> bool {
        if !self.clamped() {
            return false;
        }
        EXPIRED.fetch_add(1, Ordering::Relaxed);
        crate::debug::emit(crate::debug::sink().as_deref(), &expiry_line(site, self));
        true
    }

    /// Run one judge call under this budget, naming the site if the cap cut it short.
    ///
    /// The ordinary sites use this rather than passing `self.ms` themselves, so the "did the cap do
    /// this, or did the judge just fail fast?" test is written once. It is a measurement, not an
    /// inference: an expiry is a `None` that took the whole budget, which is exactly the shape the
    /// transports give a timeout.
    ///
    /// Sites that already time the call themselves (the language guard, for its own #661 line) call
    /// [`Self::note_expiry`] directly instead.
    pub fn run<T>(&self, site: &str, call: impl FnOnce(u64) -> Option<T>) -> Option<T> {
        let start = std::time::Instant::now();
        let answer = call(self.ms);
        if answer.is_none() && start.elapsed() >= std::time::Duration::from_millis(self.ms) {
            self.note_expiry(site);
        }
        answer
    }
}

/// The one line an expiry writes, e.g. `judge-deadline: site=stop-axis cap_ms=5000 ms=5000`.
///
/// Names the site, the cap and the budget actually used, and carries no prompt, no path and no URL
/// for the same reason the judge line does not (#661): this is read in a `--debug` file an operator
/// pastes into an issue.
#[must_use]
pub fn expiry_line(site: &str, budget: &JudgeBudget) -> String {
    format!(
        "judge-deadline: site={site} cap_ms={} ms={} outcome=expired\n",
        budget.cap_ms, budget.ms
    )
}

/// How many judgements this process has cut short since it started.
static EXPIRED: AtomicU64 = AtomicU64::new(0);

/// The process-wide expiry count.
///
/// Process-wide rather than per-session because the sites that expire hold no session state — a
/// `JudgeTransport` is all they are given. It is reported in the session's own counters line, so a
/// reader of one debug file still sees the number for that session.
#[must_use]
pub fn expired_count() -> u64 {
    EXPIRED.load(Ordering::Relaxed)
}

/// Reset the count. Only useful from a test that asserts an absolute number.
pub fn reset_expired() {
    EXPIRED.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every falsy spelling, every malformed value, and "unset" leave the deadline OFF. A typo must
    /// never start cutting judgements short.
    #[test]
    fn only_a_truthy_word_or_a_positive_number_arms_the_deadline() {
        for off in [
            None,
            Some(""),
            Some("   "),
            Some("0"),
            Some("false"),
            Some("NO"),
            Some("off"),
            Some("disabled"),
            Some("5s"),
            Some("-1"),
        ] {
            assert_eq!(cap_ms_from(off), 0, "{off:?} must be off");
        }
        for on in ["1", "true", "YES", "on", " Enabled ", "true "] {
            assert_eq!(
                cap_ms_from(Some(on)),
                DEFAULT_JUDGE_DEADLINE_MS,
                "{on:?} must mean on at the default cap"
            );
        }
        assert_eq!(cap_ms_from(Some("800")), 800, "an explicit cap is honoured");
        assert_eq!(cap_ms_from(Some(" 800 ")), 800, "and it is trimmed");
    }

    /// Off is the site's own number, byte for byte — the default-off arm must be indistinguishable
    /// from the pre-#696 code.
    #[test]
    fn an_off_cap_returns_the_site_default_untouched() {
        let budget = JudgeBudget::for_site(20_000, 0);
        assert_eq!(budget.ms, 20_000);
        assert!(!budget.is_on());
        assert!(
            !budget.clamped(),
            "off is never a clamp, so nothing is counted"
        );
        assert_eq!(cap_ms_from_env_for(&[]), 0);
    }

    /// On, the tighter number always wins, in both directions: a generous site is pulled down to the
    /// cap, and a site already under it keeps its own.
    #[test]
    fn an_on_cap_clamps_down_but_never_relaxes_up() {
        let pulled = JudgeBudget::for_site(30_000, 5_000);
        assert_eq!(pulled.ms, 5_000);
        assert!(pulled.clamped());

        let already_tighter = JudgeBudget::for_site(2_000, 5_000);
        assert_eq!(already_tighter.ms, 2_000, "a tighter site is untouched");
        assert!(!already_tighter.clamped(), "and is not counted as clamped");
    }

    /// The expiry is counted only for a clamped budget, and the line names the site and the cap.
    #[test]
    fn an_expiry_is_counted_and_named_only_when_clamped() {
        reset_expired();
        let start = expired_count();

        let unclamped = JudgeBudget::for_site(2_000, 5_000);
        assert!(!unclamped.note_expiry("language"));
        assert_eq!(expired_count(), start, "an unclamped site is not an expiry");

        let clamped = JudgeBudget::for_site(10_000, 5_000);
        assert!(clamped.note_expiry("language"));
        assert_eq!(expired_count(), start + 1);

        let line = expiry_line("stop-axis", &clamped);
        assert!(line.contains("site=stop-axis"));
        assert!(line.contains("cap_ms=5000"));
        assert!(
            line.ends_with('\n'),
            "one whole line, like every sink write"
        );
    }

    /// A tiny helper so the env-free assertions above do not depend on the harness environment.
    fn cap_ms_from_env_for(keys: &[&str]) -> u64 {
        cap_ms_from(if keys.is_empty() { Some("") } else { None })
    }
}
