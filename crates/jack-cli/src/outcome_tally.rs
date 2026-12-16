//! #369: the accepted-vs-refused tally for recall-outcome reports.
//!
//! Before this file, `report_resolved_choices` counted a FAILED send the same as an accepted one:
//! both `Some(Ok)` and `Some(Err)` did `sent += 1`, and the node's classification was only ever
//! printed to the debug log. With 20 reports and 20 404s the CLI reported "reported 20 choice
//! outcome(s)" and nothing said the node had refused every one.
//!
//! The tally is the state a `jack vitals` row reads. It separates the three things that used to be
//! one number:
//!
//! * **accepted** — the node answered `2xx` ([`ReportVerdict::Accepted`]): the outcome was recorded
//!   and ranking has something to rank on;
//! * **refused** — the node answered a non-2xx ([`ReportVerdict::Rejected`], [`ReportVerdict::Federated`],
//!   [`ReportVerdict::RateLimited`]): the report left the process and did NOT land;
//! * **skipped** — no node memory id was known for the lesson, so nothing was sent at all (the
//!   lesson is a local file-store label like `l0`, not a memory the node holds).
//!
//! The tally is a pure value here so the counting is a unit test with no node and no process
//! environment. Persistence is [`OutcomeTally::write_to`] / [`OutcomeTally::read_from`]: one small
//! JSON object, best-effort, so a read-only home just leaves the last run's file in place.

use serde_json::{json, Value};

/// What the node said about one outcome report.
///
/// Mirrors `jack_sage::wire::OutcomeReport` without leaking that crate's private `wire` module: the
/// reporting path maps the node's answer into this enum once, and everything after that (counting,
/// logging, vitals) reads this vocabulary only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportVerdict {
    /// `2xx` — the node recorded the outcome.
    Accepted,
    /// `429` — inside the node's 10 s interval for this agent/memory.
    RateLimited,
    /// `409` / `400 Federated` — the memory is a retained copy from another chain; permanent.
    Federated,
    /// Any other non-2xx — e.g. `404` memory not found, `403` not readable, `501` unsupported.
    Rejected,
    /// The report could not reach the node at all (unreachable endpoint, transport failure). It
    /// did not land, so it counts as refused, but it is not a verdict the node gave.
    TransportError,
}

impl ReportVerdict {
    /// The stable word the tally, the log line and the vitals evidence use.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::RateLimited => "rate-limited",
            Self::Federated => "federated",
            Self::Rejected => "rejected",
            Self::TransportError => "transport-error",
        }
    }

    /// Whether this answer means the node recorded the report.
    #[must_use]
    pub fn is_accepted(self) -> bool {
        matches!(self, Self::Accepted)
    }

    /// Read a word written by [`Self::as_str`] back.
    #[must_use]
    pub fn parse(word: &str) -> Option<Self> {
        match word {
            "accepted" => Some(Self::Accepted),
            "rate-limited" => Some(Self::RateLimited),
            "federated" => Some(Self::Federated),
            "rejected" => Some(Self::Rejected),
            "transport-error" => Some(Self::TransportError),
            _ => None,
        }
    }

    /// Classify the `Debug` rendering `SageSurface::report_outcome` carries out of jack-sage.
    ///
    /// `jack_sage::wire` is a private module, so the surface carries the answer out as its own
    /// debug text (`Recorded { helped: .. }`, `RateLimited`, `Federated`, `Rejected { status: .. }`).
    /// This is the ONE place that shape is interpreted; an unrecognised string is a refusal rather
    /// than an acceptance, because reading an unknown answer as a success is the failure #369 is
    /// about.
    #[must_use]
    pub fn from_report_text(text: &str) -> Self {
        let head = text.trim().split([' ', '{']).next().unwrap_or_default();
        match head {
            "Recorded" => Self::Accepted,
            "RateLimited" => Self::RateLimited,
            "Federated" => Self::Federated,
            _ => Self::Rejected,
        }
    }
}

/// The running count of what the node accepted, refused, and what was skipped for want of an id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OutcomeTally {
    /// Reports the node answered `2xx` to.
    pub accepted: u64,
    /// Reports the node refused (`Rejected`, `Federated`, `RateLimited`).
    pub refused: u64,
    /// Reports the node refused with an explicit `404`/other 4xx heading (`Rejected` verdict count,
    /// kept beside `refused` so a vitals row can name the dominant refusal without re-deriving it).
    pub rejected: u64,
    /// Recalled lessons skipped because no node memory id was known for them.
    pub skipped_no_memory_id: u64,
    /// The last verdict seen, as its [`ReportVerdict::as_str`] word, for the vitals evidence.
    pub last: Option<String>,
}

impl OutcomeTally {
    /// A tally from a list of verdicts — the pure form the unit tests drive.
    #[must_use]
    pub fn with_verdicts(verdicts: impl IntoIterator<Item = ReportVerdict>) -> Self {
        let mut tally = Self::default();
        for verdict in verdicts {
            tally.record(verdict);
        }
        tally
    }

    /// Record one node answer.
    pub fn record(&mut self, verdict: ReportVerdict) {
        if verdict.is_accepted() {
            self.accepted += 1;
        } else {
            self.refused += 1;
            if matches!(verdict, ReportVerdict::Rejected) {
                self.rejected += 1;
            }
        }
        self.last = Some(verdict.as_str().to_string());
    }

    /// Reports that reached the node and were recorded.
    #[must_use]
    pub fn accepted(&self) -> u64 {
        self.accepted
    }

    /// Reports that reached the node and were refused, in any way.
    #[must_use]
    pub fn refused(&self) -> u64 {
        self.refused
    }

    /// Every report the run tried to send (accepted + refused). Skips are not sends.
    #[must_use]
    pub fn attempted(&self) -> u64 {
        self.accepted + self.refused
    }

    /// Whether the node has accepted at least one report and refused none.
    #[must_use]
    pub fn all_accepted(&self) -> bool {
        self.accepted > 0 && self.refused == 0
    }

    /// The one bounded line both the log and `jack vitals` use.
    #[must_use]
    pub fn summary_line(&self) -> String {
        format!(
            "outcome feedback: {} accepted, {} refused ({} rejected), {} skipped (no node memory id); last: {}",
            self.accepted,
            self.refused,
            self.rejected,
            self.skipped_no_memory_id,
            self.last.as_deref().unwrap_or("none")
        )
    }

    /// The tally as the small JSON object the vitals file holds.
    #[must_use]
    pub fn to_value(&self) -> Value {
        json!({
            "accepted": self.accepted,
            "refused": self.refused,
            "rejected": self.rejected,
            "skipped_no_memory_id": self.skipped_no_memory_id,
            "last": self.last,
        })
    }

    /// Read a tally back; a malformed or partial object reads as the counts it carries (missing
    /// fields are zero), so a hand-edited file never hides the run.
    #[must_use]
    pub fn from_value(value: &Value) -> Self {
        let n = |key: &str| value.get(key).and_then(Value::as_u64).unwrap_or(0);
        Self {
            accepted: n("accepted"),
            refused: n("refused"),
            rejected: n("rejected"),
            skipped_no_memory_id: n("skipped_no_memory_id"),
            last: value
                .get("last")
                .and_then(Value::as_str)
                .map(str::to_string),
        }
    }

    /// Write the tally beside the run's local state. Best-effort: a home the process cannot write
    /// leaves the previous file (if any) in place rather than failing the turn.
    pub fn write_to(&self, path: &std::path::Path) {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(
            path,
            serde_json::to_vec(&self.to_value()).unwrap_or_default(),
        );
    }

    /// Read the tally the last reporting run wrote. `None` when the file does not exist (no run has
    /// reported yet) or cannot be parsed — the vitals row distinguishes the two from a real zero.
    #[must_use]
    pub fn read_from(path: &std::path::Path) -> Option<Self> {
        let body = std::fs::read_to_string(path).ok()?;
        let value: Value = serde_json::from_str(&body).ok()?;
        Some(Self::from_value(&value))
    }
}

/// The file name [OutcomeTally] is persisted under the config home; the `jack vitals` row reads
/// the same path.
pub const TALLY_FILE_NAME: &str = "outcome-tally.json";

/// Where the last outcome-report tally lives under the config home.
#[must_use]
pub fn vitals_path(config_home: &std::path::Path) -> std::path::PathBuf {
    config_home.join(TALLY_FILE_NAME)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #369: an accepted report and a refused report are counted apart — this is the property the
    /// old `sent += 1` broke by counting both as "sent".
    #[test]
    fn accepted_and_refused_are_counted_apart() {
        let mut tally = OutcomeTally::default();
        tally.record(ReportVerdict::Accepted);
        tally.record(ReportVerdict::Rejected);
        tally.record(ReportVerdict::Rejected);
        tally.record(ReportVerdict::RateLimited);
        assert_eq!(tally.accepted(), 1);
        assert_eq!(tally.refused(), 3);
        assert_eq!(tally.rejected, 2);
        assert_eq!(tally.attempted(), 4);
        assert!(!tally.all_accepted());
        assert_eq!(tally.last.as_deref(), Some("rate-limited"));
    }

    /// A run where every report was accepted is the only state `all_accepted` reports — and a run
    /// with no reports at all is not "all accepted" (nothing was proved).
    #[test]
    fn all_accepted_requires_a_real_acceptance_and_no_refusal() {
        assert!(!OutcomeTally::default().all_accepted());
        let good = OutcomeTally::with_verdicts([ReportVerdict::Accepted, ReportVerdict::Accepted]);
        assert!(good.all_accepted());
        let mixed =
            OutcomeTally::with_verdicts([ReportVerdict::Accepted, ReportVerdict::Federated]);
        assert!(!mixed.all_accepted());
        assert_eq!(mixed.accepted(), 1);
        assert_eq!(mixed.refused(), 1);
    }

    /// The tally round-trips through the JSON vitals file, and a partial object reads as zero for
    /// the absent fields rather than failing.
    #[test]
    fn the_tally_round_trips_through_json() {
        let tally = OutcomeTally {
            accepted: 2,
            refused: 5,
            rejected: 5,
            skipped_no_memory_id: 7,
            last: Some("rejected".to_string()),
        };
        assert_eq!(OutcomeTally::from_value(&tally.to_value()), tally);
        let partial = OutcomeTally::from_value(&json!({"accepted": 1}));
        assert_eq!(partial.accepted, 1);
        assert_eq!(partial.refused, 0);
        assert_eq!(partial.last, None);
    }

    /// The debug text the surface carries out of jack-sage classifies the same way the wire's
    /// `OutcomeReport` does, and an unknown text is a refusal rather than a silent acceptance.
    #[test]
    fn report_text_classifies_acceptance_and_refusal() {
        assert_eq!(
            ReportVerdict::from_report_text("Recorded { helped: 1, hurt: 0, unused: 0 }"),
            ReportVerdict::Accepted
        );
        assert_eq!(
            ReportVerdict::from_report_text("RateLimited"),
            ReportVerdict::RateLimited
        );
        assert_eq!(
            ReportVerdict::from_report_text("Federated"),
            ReportVerdict::Federated
        );
        assert_eq!(
            ReportVerdict::from_report_text("Rejected { status: 404, detail: \"not found\" }"),
            ReportVerdict::Rejected
        );
        assert_eq!(
            ReportVerdict::from_report_text("something else"),
            ReportVerdict::Rejected
        );
    }

    /// The summary line names every count, so a vitals row can print it verbatim.
    #[test]
    fn the_summary_line_names_every_count() {
        let tally = OutcomeTally {
            accepted: 3,
            refused: 1,
            rejected: 1,
            skipped_no_memory_id: 4,
            last: Some("rejected".to_string()),
        };
        let line = tally.summary_line();
        assert!(line.contains("3 accepted"), "{line}");
        assert!(line.contains("1 refused"), "{line}");
        assert!(line.contains("1 rejected"), "{line}");
        assert!(line.contains("4 skipped"), "{line}");
        assert!(line.contains("last: rejected"), "{line}");
    }
}
