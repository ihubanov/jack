//! #807 — the **self-correction** switch, DEFAULT OFF.
//!
//! The bug (#807, and the lesson behind it #752): a long session produced the same class of
//! self-correction over and over — "a harness monitor isn't an OS process", "size queries go
//! through the tunnel ports", "log entries from before the re-shard are stale". Each correction is a
//! durable fact, but nothing persisted it, so after the next fold the model re-derived the wrong
//! version. Per #752 a wrong belief is not unlearned by more folded text; the correction has to
//! **replace** the wrong claim.
//!
//! What runs when the switch is on, and what does not run when it is off:
//!
//! - **on** — the reply of a completed turn is scanned for the issue's own correction phrases; at
//!   most [`crate::SELF_CORRECTIONS_MAX_PER_TURN`] recovered claims are staged as superseding facts
//!   (`remember_fact`'s own surface), a per-subject ledger rides every later fold in a bounded
//!   `Corrections` section, and one judge read may steer a reply that restates a superseded value.
//! - **off** — no scan, no section, no extra wire field, no judge call. The turn path is byte-identical
//!   to today; `self_corrections_is_inert_when_off` pins that at the fold seam.
//!
//! The polarity and the truthiness rule are [`crate::CWD_JUDGE_ENV`](crate::cwd_deliverable)'s,
//! copied rather than re-derived: one env const, read once at session start, and **unset means
//! off**. That polarity is the right one here too — this mechanism writes to the memory store on the
//! model's behalf, and its false-positive rate has never been measured.

/// The environment variable that turns self-correction persistence on (#807).
///
/// One setting, read once at session start, a pure truthiness function over the raw value — the same
/// shape as `JACK_CWD_JUDGE` (#604), `JACK_SANDBOX` (#428) and `JACK_CWD_SNAPSHOT`. Polarity is
/// theirs: **unset means off**, because this half stages writes on the model's behalf and has never
/// been A/B'd.
pub const SELF_CORRECTIONS_ENV: &str = "JACK_SELF_CORRECTIONS";

/// Whether this session persists self-corrections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelfCorrections {
    /// No scan, no supersede, no section, no judge call. **This is the default.**
    #[default]
    Off,
    /// An explicit truthy `JACK_SELF_CORRECTIONS` turned the mechanism on.
    On,
}

impl SelfCorrections {
    /// Whether the mechanism runs at all.
    #[must_use]
    pub fn is_on(self) -> bool {
        matches!(self, SelfCorrections::On)
    }

    /// The setting's own truthiness rule, over any `JACK_SELF_CORRECTIONS` value.
    ///
    /// Case-insensitive `1`/`true`/`yes`/`on` enables it; **unset, empty, or any other value leaves
    /// it off**. Pure, so the rule is unit-testable without mutating — or racing on — the process
    /// environment.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        let enabled = value
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes" | "on"));
        if enabled {
            SelfCorrections::On
        } else {
            SelfCorrections::Off
        }
    }

    /// Resolve the setting from the process environment (see [`SELF_CORRECTIONS_ENV`]).
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_value(std::env::var(SELF_CORRECTIONS_ENV).ok().as_deref())
    }
}

/// How many corrections one turn may stage (design §1, bound "b").
///
/// Three is the design's number and it is a *false-positive* bound, not a cost bound: a reply that
/// corrects four things at once is usually restating one subject in several ways, and the per-subject
/// dedupe already collapses those. A fourth distinct subject is the rare tail.
pub const SELF_CORRECTIONS_MAX_PER_TURN: usize = 3;

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule is exactly `JACK_CWD_JUDGE`'s: the four truthy spellings in any case, nothing else.
    #[test]
    fn truthy_matches_the_established_set() {
        for v in ["1", "true", "TRUE", " True ", "yes", "on", "ON"] {
            assert_eq!(
                SelfCorrections::from_value(Some(v)),
                SelfCorrections::On,
                "{v:?}"
            );
        }
        for v in ["0", "false", "no", "off", "", "  ", "x", "2"] {
            assert_eq!(
                SelfCorrections::from_value(Some(v)),
                SelfCorrections::Off,
                "{v:?}"
            );
        }
    }

    /// The default is OFF and an unset variable is off — the polarity that keeps the shipped default
    /// byte-identical.
    #[test]
    fn unset_is_off_and_off_is_the_default() {
        assert_eq!(SelfCorrections::from_value(None), SelfCorrections::Off);
        assert_eq!(SelfCorrections::default(), SelfCorrections::Off);
        assert!(!SelfCorrections::default().is_on());
        assert!(SelfCorrections::On.is_on());
    }

    /// The env NAME is the contract: a rename would silently leave an operator's export inert.
    #[test]
    fn the_env_name_is_pinned() {
        assert_eq!(SELF_CORRECTIONS_ENV, "JACK_SELF_CORRECTIONS");
    }
}
