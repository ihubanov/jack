//! #564: a configurable **resident-memory ceiling** for this process.
//!
//! The field incident: an architect session grew to 14 GB and was OOM-killed, thrashing the
//! machine. Whatever the exact cause, the failure mode is that a runaway session keeps **accepting
//! new sub-agents** — each a fresh pile of transcript, tool payload and wire copies — right up to
//! the point the kernel kills it. A session that is already enormous should stop multiplying
//! itself, and say so, before it takes the operator's machine with it.
//!
//! So: an operator sets `JACK_MEMORY_CEILING_MIB`, and at every spawn boundary the process
//! compares its own `VmRSS` against that ceiling —
//!
//! * **80% or more** of the ceiling: a warning rides the lead's notices, and the spawn still runs.
//! * **at or over** the ceiling: the spawn is **refused** with a message naming the ceiling and the
//!   current usage, so the lead sees why rather than an unexplained failure.
//!
//! Default is **off** (`0`/unset): a session with no operator ceiling behaves exactly as before,
//! so this can never change an existing run.
//!
//! **A measurement we do not have never refuses.** Where `/proc` is unreadable (or absent), the
//! verdict is [`Ceiling::Off`]: refusing work because the gauge failed would turn a diagnostic into
//! an outage.

use crate::dynmem::rss_kb;

/// The environment variable an operator sets to cap this process's resident memory, in MiB.
pub const MEM_CEILING_ENV: &str = "JACK_MEMORY_CEILING_MIB";

/// The fraction of the ceiling at which a spawn warns but still runs.
const WARN_PERCENT: u64 = 80;

/// What the memory ceiling says about a spawn right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ceiling {
    /// No ceiling configured, or it cannot be measured — the spawn is unconstrained.
    Off,
    /// Under the warn line.
    Below,
    /// At or over the warn line but under the ceiling: run, and tell the lead.
    Warn {
        /// This process's resident size when checked.
        rss_mib: u64,
        /// The configured ceiling.
        ceiling_mib: u64,
    },
    /// At or over the ceiling: do not spawn.
    Refuse {
        /// This process's resident size when checked.
        rss_mib: u64,
        /// The configured ceiling.
        ceiling_mib: u64,
    },
}

impl Ceiling {
    /// Whether this verdict forbids the spawn.
    #[must_use]
    pub fn refuses(self) -> bool {
        matches!(self, Ceiling::Refuse { .. })
    }

    /// The lead-facing warning, when the run is over the warn line.
    #[must_use]
    pub fn warning(self) -> Option<String> {
        match self {
            Ceiling::Warn {
                rss_mib,
                ceiling_mib,
            } => Some(format!(
                "jack-memory-ceiling: using {rss_mib} MiB of the {ceiling_mib} MiB ceiling \
                 (over {WARN_PERCENT}%); sub-agents will be refused at the ceiling"
            )),
            _ => None,
        }
    }

    /// The refusal text, when the ceiling is reached. Names the variable so the operator knows
    /// which knob to raise, and the numbers so the lead can report the state it saw.
    #[must_use]
    pub fn refusal(self) -> Option<String> {
        match self {
            Ceiling::Refuse {
                rss_mib,
                ceiling_mib,
            } => Some(format!(
                "refusing to spawn a sub-agent: jack is using {rss_mib} MiB, at or over the \
                 {ceiling_mib} MiB memory ceiling. Raise or unset {MEM_CEILING_ENV} to allow more, \
                 or end the session to free its memory. No child was started."
            )),
            _ => None,
        }
    }
}

/// The verdict for a given configured ceiling and measured RSS.
///
/// The pure half, so every arm is testable without touching the process environment or the
/// machine's actual memory:
///
/// * `ceiling_mib` unset, unparseable, or zero → [`Ceiling::Off`] (a bad or absent override must
///   never forbid a spawn).
/// * `rss_kb` unmeasured → [`Ceiling::Off`] (a gauge we do not have never refuses).
/// * at or over the ceiling → [`Ceiling::Refuse`]; at or over [`WARN_PERCENT`] → [`Ceiling::Warn`].
#[must_use]
pub fn verdict(ceiling_mib: Option<&str>, rss_kb: Option<u64>) -> Ceiling {
    let Some(ceiling) = ceiling_mib
        .map(str::trim)
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
    else {
        return Ceiling::Off;
    };
    let Some(kb) = rss_kb else {
        return Ceiling::Off;
    };
    let rss_mib = kb / 1024;
    if rss_mib >= ceiling {
        return Ceiling::Refuse {
            rss_mib,
            ceiling_mib: ceiling,
        };
    }
    if rss_mib.saturating_mul(100) >= ceiling.saturating_mul(WARN_PERCENT) {
        return Ceiling::Warn {
            rss_mib,
            ceiling_mib: ceiling,
        };
    }
    Ceiling::Below
}

/// The verdict for this process right now: the configured ceiling against its own resident size.
#[must_use]
pub fn evaluate() -> Ceiling {
    verdict(std::env::var(MEM_CEILING_ENV).ok().as_deref(), rss_kb())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ceiling of 1000 MiB read against an RSS expressed in MiB.
    fn at(rss_mib: u64) -> Ceiling {
        verdict(Some("1000"), Some(rss_mib * 1024))
    }

    #[test]
    fn no_ceiling_never_bounds_anything() {
        assert_eq!(verdict(None, Some(8 * 1024 * 1024)), Ceiling::Off);
        assert_eq!(verdict(Some(""), Some(8 * 1024 * 1024)), Ceiling::Off);
        assert_eq!(verdict(Some("0"), Some(8 * 1024 * 1024)), Ceiling::Off);
        assert_eq!(verdict(Some("lots"), Some(8 * 1024 * 1024)), Ceiling::Off);
    }

    /// A gauge that failed must not become an outage: no measurement never refuses.
    #[test]
    fn an_unmeasurable_rss_never_refuses() {
        assert_eq!(verdict(Some("1000"), None), Ceiling::Off);
    }

    #[test]
    fn below_the_warn_line_is_silent() {
        assert_eq!(at(100), Ceiling::Below);
        assert_eq!(at(799), Ceiling::Below);
        assert!(at(799).warning().is_none());
    }

    #[test]
    fn at_the_warn_line_it_warns_and_still_allows() {
        let warned = at(800);
        assert_eq!(
            warned,
            Ceiling::Warn {
                rss_mib: 800,
                ceiling_mib: 1000
            }
        );
        assert!(!warned.refuses(), "a warning must not block the spawn");
        let text = warned.warning().expect("a warning");
        assert!(text.contains("800 MiB"), "{text}");
        assert!(text.contains("1000 MiB"), "{text}");
    }

    #[test]
    fn at_the_ceiling_it_refuses_and_names_the_knob() {
        let refused = at(1000);
        assert!(refused.refuses());
        let text = refused.refusal().expect("a refusal");
        assert!(text.contains("1000 MiB"), "{text}");
        assert!(text.contains(MEM_CEILING_ENV), "names the variable: {text}");
        assert!(text.contains("No child was started"), "{text}");
        assert!(refused.warning().is_none(), "a refusal is not a warning");
    }

    #[test]
    fn over_the_ceiling_also_refuses() {
        assert!(
            at(14_000).refuses(),
            "the incident's 14 GB is over any ceiling"
        );
    }

    /// The boundary is inclusive on both thresholds: exactly 80% warns, exactly the ceiling
    /// refuses. An exclusive comparison would let a session sit one byte below and never speak.
    #[test]
    fn the_thresholds_are_inclusive() {
        assert!(matches!(at(800), Ceiling::Warn { .. }));
        assert!(matches!(at(1000), Ceiling::Refuse { .. }));
    }
}
