//! #807 — the **self-correction** switch, DEFAULT ON.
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
//! The polarity and the rule are [`crate::CWD_JUDGE_ENV`](crate::cwd_deliverable)'s, copied rather
//! than re-derived: one env const, read once at session start, and **unset means on** since the
//! #824 promotion — an explicit falsy spelling is the opt-out.

/// The environment variable that turns self-correction persistence on (#807).
///
/// One setting, read once at session start, a pure function over the raw value — the same shape as
/// `JACK_CWD_JUDGE` (#604) and `JACK_CWD_SNAPSHOT`, which both promoted to default-ON the same way.
/// Polarity is theirs: **the default is ON**, and an explicit falsy value is the opt-out.
pub const SELF_CORRECTIONS_ENV: &str = "JACK_SELF_CORRECTIONS";

/// Whether this session persists self-corrections.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SelfCorrections {
    /// No scan, no supersede, no section, no judge call. The opt-out.
    Off,
    /// The mechanism runs. Unset, empty and every unrecognised value land here. **This is the
    /// default.**
    #[default]
    On,
}

impl SelfCorrections {
    /// Whether the mechanism runs at all.
    #[must_use]
    pub fn is_on(self) -> bool {
        matches!(self, SelfCorrections::On)
    }

    /// The setting's own polarity rule, over any `JACK_SELF_CORRECTIONS` value.
    ///
    /// The default is **ON**: unset, empty and every unrecognised value leave it on. An explicit
    /// falsy spelling — `0`, `false`, `no`, `off`, case-insensitive and trimmed — is the opt-out.
    /// Pure, so the rule is unit-testable without mutating — or racing on — the process
    /// environment.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        let off = value
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .is_some_and(|v| matches!(v.as_str(), "0" | "false" | "no" | "off"));
        if off {
            SelfCorrections::Off
        } else {
            SelfCorrections::On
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

    /// The established falsy spellings opt out, in any case; nothing else does.
    #[test]
    fn falsy_matches_the_established_set() {
        for v in ["0", "false", "FALSE", " False ", "no", "off", "OFF"] {
            assert_eq!(
                SelfCorrections::from_value(Some(v)),
                SelfCorrections::Off,
                "{v:?}"
            );
        }
        for v in [
            "1", "true", "TRUE", " True ", "yes", "on", "ON", "", "  ", "x", "2",
        ] {
            assert_eq!(
                SelfCorrections::from_value(Some(v)),
                SelfCorrections::On,
                "{v:?}"
            );
        }
    }

    /// The default is ON and an unset variable is on — the promotion this issue is about. An
    /// explicit falsy value is the opt-out.
    #[test]
    fn unset_is_on_and_on_is_the_default() {
        assert_eq!(SelfCorrections::from_value(None), SelfCorrections::On);
        assert_eq!(SelfCorrections::default(), SelfCorrections::On);
        assert!(SelfCorrections::default().is_on());
        assert!(!SelfCorrections::Off.is_on());
    }

    /// The env NAME is the contract: a rename would silently leave an operator's export inert.
    #[test]
    fn the_env_name_is_pinned() {
        assert_eq!(SELF_CORRECTIONS_ENV, "JACK_SELF_CORRECTIONS");
    }
}
