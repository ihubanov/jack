//! The **live judge** for the active-thread tier (#221) — the adapter that answers the tier's two
//! [`ThreadJudge`] checks with the real judge client ([`crate::judge::judge_yes_no`]).
//!
//! Slice 1 shipped the tier pure, behind the **sync** [`ThreadJudge`] trait with only
//! [`UnreachableJudge`](crate::thread::UnreachableJudge). Slice 2 shipped the judge **client**
//! ([`crate::judge`]) — an async, fire-and-forget `POST <url>/v1/judge`. This module is the missing
//! adapter: it turns the tier's two questions into the judge's yes/no checks, reads the calibrated
//! `p_yes`, and returns the tier's own shapes ([`Objective`], the retired pin ids).
//!
//! # Why a synchronous seam over an asynchronous client
//!
//! The tier's [`ThreadJudge`] is deliberately **sync** so the whole state machine stays unit-testable
//! with no network. The judge client is async. Rather than make the pure tier async (and its tests
//! too), this adapter holds a **callable** and drives it synchronously; the callable is the only
//! thing that touches the network. In tests the callable is a **fake HTTP** that returns a canned
//! verdict; in production [`live_thread_judge`] wraps the real async client with a `block_on`.
//!
//! Because the tier runs **fire-and-forget off the turn path**, that `block_on` must run off the
//! session's async runtime — the wiring site is a `spawn_blocking` (or a dedicated thread), never the
//! turn itself. A judge that cannot be reached fails **open**: every check returns `None`, the tier
//! is a quiet no-op, and the turn is never an error.
//!
//! # The checks, and the one thing that is AWAITING
//!
//! Two questions per the tier contract, plus the retirement read:
//!
//! - [`pin_check`] — does this turn **define the objective / referent**? A yes pins the turn verbatim.
//! - [`switch_check`] — is this a **clean switch** to unrelated work? A yes lets the tier retire the
//!   stale objectives left by work that has moved on.
//! - [`retire_check`] — does this turn **resolve or complete** an existing objective? A yes (bar
//!   [`JUDGE_BAR`], `0.7`) retires that pin. Asked once **per pin**, all in one
//!   request so a full set rides one cached prefix.
//!
//! **AWAITING OPERATOR — the exact wording.** The tier's check strings are not settled: the
//! issue/ledger give the *behaviour* but not the check strings. The wording below is modelled on
//! the two sanctioned, operator-authored analogue judges that ARE staged — one a tailored check
//! about a `request`, with the near-miss named in `no_if`, the other carrying the restatement trap
//! in `no_if` — and carries the ledger #228 constraints (`441614b0`: retire bar 0.7;
//! `1a817c45`: an acknowledgement
//! never retires). It is **provisional**: the mechanism is the deliverable, the strings are flagged
//! for the operator to pin.

use std::collections::BTreeMap;
#[cfg(any(feature = "live-transport", test))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{json, Value};

use crate::judge::{Effort, JudgeConfig, YesNoCheck};
use crate::judge_deadline::JudgeBudget;
use crate::thread::{Objective, Pin, ThreadJudge};
use crate::virtualize::{FoldLimits, DEFAULT_CONTEXT_WINDOW};

/// The probability a check must reach to act: the pin/retire bar (ledger #228 row
/// `441614b0`, "retire a pin when the reply resolves it (bar 0.7)").
pub const JUDGE_BAR: f64 = 0.7;

/// Budget for the **per-turn pin check**. The per-turn gate uses the fast path; sized above the tail
/// so a slow judgement fails open rather than cutting off a real answer.
pub const PIN_TIMEOUT_MS: u64 = 30_000;

/// Budget for the **batched retire check**: one request carries a check per existing pin, and a full
/// set takes appreciably longer than a single read (ledger #228 row `9b10bec`, "batched resolve-check
/// 60 s, single 30 s").
pub const RETIRE_TIMEOUT_MS: u64 = 60_000;

/// Budget for the **report-back gate** check (#223). A one-off content read of the model's final
/// message against the folded report; sized like the per-turn pin check (`PIN_TIMEOUT_MS`), so a
/// slow judgement fails open rather than holding the turn.
pub const REPORT_BACK_TIMEOUT_MS: u64 = 30_000;

/// Check 1a — is this turn the user **setting the objective or referent**? A yes pins it verbatim.
///
/// `no_if` names the near-misses outright (acknowledgement, status, restatement): naming the case
/// that *looks* like a yes is the highest-value thing a check does (see `judge::YesNoCheck`).
#[must_use]
pub fn pin_check() -> YesNoCheck {
    YesNoCheck::new(
        "Is this turn the user setting the objective or the referent for the work?",
        "the turn states what the user wants done, which subject is in play, or what a name \
         means — a fresh ask, a corrected objective, or a definition of a term",
        "the turn is an acknowledgement, a status request, a continuation or restatement of an \
         objective already set, or a question that does not (re)define what is being worked on",
    )
}

/// Check 1b — is this a **clean switch** to unrelated work? Left un-evicted, old objectives survive
/// a switch — the dilution defect the tier exists to avoid; this check is the signal that lets
/// [`crate::thread`] retire them.
#[must_use]
pub fn switch_check() -> YesNoCheck {
    YesNoCheck::new(
        "Does this turn start work unrelated to the objectives already in progress?",
        "the user has moved to a different task or subject that has no bearing on the earlier work",
        "the turn continues, refines, or is part of the same work already under way",
    )
}

/// Check 3 (groups mode, #221 slice 8) — the binary **objective-head vs referent** classify of an
/// already-pinnable turn. Binary is far more reliable on the local model than an N-way clustering
/// judgement, so groups read a single boolean rather than asking "which objective does this belong
/// to?". Wording is the operator's `HEAD_CHECK`, quoted verbatim in the issue notes. `Some(true)`
/// pins an objective-head; `Some(false)` a referent; unreachable/below-bar **fails toward objective**.
#[must_use]
pub fn head_check() -> YesNoCheck {
    YesNoCheck::new(
        "Is this user message itself an OBJECTIVE/GOAL to pursue — something to build, find, fix, or \
         answer — as opposed to merely naming or binding a TERM/referent the conversation will refer \
         to?",
        "it states a goal, a deliverable, or a question-to-resolve — the thing to DO",
        "it mainly introduces or names a referent/entity ('my table', 'the blocker') rather than \
         being the goal",
    )
}

/// The **report-back gate** check (#223) — did the model's final message actually report the
/// outcome of the finished background work to the user?
///
/// This is a **content** judgement, not a keyword match (the issue's explicit requirement): the
/// near-miss is named in `no_if` — a message that *mentions* the work or says it is "done" without
/// conveying what it produced or whether it succeeded is a **no**, because the user is still not
/// told the outcome. Wording is Jack's own design (no upstream exact string is readable here);
/// the check's *shape* — a tailored yes/no with the near-miss declared — is the sanctioned pattern
/// ([`pin_check`]).
#[must_use]
pub fn report_back_check() -> YesNoCheck {
    YesNoCheck::new(
        "Does this final message tell the user the outcome of the finished background work?",
        "it conveys what the work produced and whether it succeeded or failed — the result the \
         user was waiting for",
        "it does not convey the outcome — it talks about something else, only acknowledges that \
         work happened or is 'done', or names the task without saying what it produced",
    )
}

/// The report-back gate's verdict, interpreted: `Some(true)` when the check reached [`JUDGE_BAR`]
/// (the message reports the outcome, so the gate does **not** fire), `Some(false)` when it was
/// answered below the bar, and `None` — fail-open — when the judge was unreachable or did not
/// answer the check. Pure, so the bar is testable with no network. The caller fires the gate only
/// on `Some(false)`: an unanswered judgement never forces a turn.
#[must_use]
pub fn report_back_from_verdict(verdict: &BTreeMap<String, f64>) -> Option<bool> {
    verdict.get("report").map(|p| *p >= JUDGE_BAR)
}

/// The report-back gate's judgement over a transport (#223): ask the one content check of the
/// model's `final_message`, given the folded `report` it was supposed to convey. Fail-open — an
/// unreachable judge (`None`) means the gate does not fire.
#[must_use]
pub fn did_report_back(
    transport: &dyn JudgeTransport,
    report: &str,
    final_message: &str,
) -> Option<bool> {
    let mut checks = BTreeMap::new();
    checks.insert("report".to_string(), report_back_check());
    let context = json!({ "report": report, "final_message": final_message });
    let budget = JudgeBudget::from_env(REPORT_BACK_TIMEOUT_MS);
    let verdict = budget.run("report-back", |ms| {
        transport.judge(&context, &checks, Some(Effort::High), ms)
    })?;
    report_back_from_verdict(&verdict)
}

/// Budget for the **sufficiency** check (#225 part 2) — one fire-and-forget read per fold, off the
/// turn path, sized like the other single-read checks.
pub const SUFFICIENCY_TIMEOUT_MS: u64 = 30_000;

/// The **sufficiency** check (#225 part 2) — after a fold, was the recalled context enough to
/// address the user's latest ask? The rate of low `p` across many real folds is the decision gate
/// for a heavier agentic context-builder, so the wording names the near-miss (recalled material
/// that is merely adjacent to the ask) explicitly.
#[must_use]
pub fn sufficiency_check() -> YesNoCheck {
    YesNoCheck::new(
        "Do the recalled memories contain what is needed to address the user's latest ask?",
        "the recalled items carry the ask's subject, prior decisions, or facts the answer depends \
         on",
        "the recalled items are only adjacent to the ask — a related topic, a stale objective, or \
         generic conversation — and the ask needs context that is not there",
    )
}

/// Interpret the sufficiency verdict: the judge's yes-probability, or `None` (fail-open) when the
/// check was not answered. Pure, so the line's `p=` value is testable with no network.
#[must_use]
pub fn sufficiency_from_verdict(verdict: &BTreeMap<String, f64>) -> Option<f64> {
    verdict.get("sufficiency").copied()
}

/// Judge the recalled context against the cue (#225 part 2). `None` — fail-open — when the judge is
/// unreachable or does not answer. The caller logs `sufficiency: p=… recalled=N`; `p=null` is the
/// honest form of "not measured", never a fabricated `0.0`.
#[must_use]
pub fn did_recall_suffice(
    transport: &dyn JudgeTransport,
    cue: &str,
    recalled: &str,
) -> Option<f64> {
    let mut checks = BTreeMap::new();
    checks.insert("sufficiency".to_string(), sufficiency_check());
    let context = json!({ "asked": cue, "recalled": recalled });
    let budget = JudgeBudget::from_env(SUFFICIENCY_TIMEOUT_MS);
    let verdict = budget.run("sufficiency", |ms| {
        transport.judge(&context, &checks, Some(Effort::High), ms)
    })?;
    sufficiency_from_verdict(&verdict)
}

/// Check 2 — does this turn **resolve or complete** the objective carried by `old`? The retired pin's
/// verbatim text is named in the question so one batched request can ask about every pin.
///
/// `no_if` carries the ledger's acknowledgement rule (`1a817c45`, "never retire a rule/name/convention
/// on acknowledgement"): a pure acknowledgement is a near-miss that must not retire.
#[must_use]
pub fn retire_check(old: &str) -> YesNoCheck {
    YesNoCheck::new(
        &format!("Does this turn resolve or complete the objective: \"{old}\"?"),
        "the objective is now done, abandoned, or replaced by a newer one, so it is no longer part \
         of the live thread",
        "the objective is still open, or this turn only acknowledges or refers to it without \
         resolving it — an acknowledgement never retires",
    )
}

/// The normalised **topic key** for a turn's objective. A yes/no judge cannot emit a free-form topic
/// label, so the topic is derived from the verbatim text itself (lowercased, whitespace-collapsed):
/// pins whose text does not match are the unrelated objectives a switch must evict, and the key is
/// what the tier's token-overlap relevance ranks on. A proxy for the judge's own relevance read; it
/// arrives with the operator's pinned wording.
#[must_use]
pub fn topic_key(turn_text: &str) -> String {
    turn_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// The tier's check-1 verdict, interpreted. [`PIN_CHECK`](pin_check)'s `p_yes` at/above
/// [`JUDGE_BAR`] means an objective turn; [`switch_check`]'s read sets `topic_switch`. Pure, so the
/// bar and the topic derivation are testable with no network.
#[must_use]
pub fn objective_from_verdict(pin_yes: f64, switch_yes: f64, turn_text: &str) -> Option<Objective> {
    if pin_yes < JUDGE_BAR {
        return None;
    }
    Some(Objective {
        topic: topic_key(turn_text),
        topic_switch: switch_yes >= JUDGE_BAR,
    })
}

/// The tier's check-2 verdicts, interpreted: the ids of `existing` whose `p_yes` reached
/// [`JUDGE_BAR`]. Pure. Ids the judge did not answer, or answered below the bar, are kept.
#[must_use]
pub fn retired_from_verdicts(verdicts: &BTreeMap<String, f64>, existing: &[Pin]) -> Vec<String> {
    existing
        .iter()
        .filter(|p| verdicts.get(&p.id).is_some_and(|p_yes| *p_yes >= JUDGE_BAR))
        .map(|p| p.id.clone())
        .collect()
}

/// The sync seam over the async judge client: given a shared `context`, a map of checks, an optional
/// effort and a timeout, return `{ id → p_yes }`, or `None` when the judgement did not happen.
/// Production uses the transport built by [`live_thread_judge`]; tests pass a **fake HTTP** returning
/// a canned verdict. This is the one thing that touches the network, and it is the only reason the
/// tier's otherwise-pure [`ThreadJudge`] can be asked a real question.
pub trait JudgeTransport: Send + Sync {
    /// Ask the judge one or more yes/no checks about one shared context, or `None` when the
    /// judgement did not happen (unreachable, non-2xx, timeout, unreadable shape — all fail-open).
    fn judge(
        &self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>>;

    /// #661: the **coarse class** of the endpoint this transport reaches, for the one-line-per-call
    /// report the stop and the language check emit.
    ///
    /// Deliberately an enum, not a `&str`: #661's rule is that a judge line must never carry the URL,
    /// the model or a key, and an argument is a channel. A fake, a counting wrapper, or a test
    /// double answers [`EndpointClass::None`] unless it overrides this, so an unclassified transport
    /// can never accidentally claim `http`.
    fn endpoint_class(&self) -> EndpointClass {
        EndpointClass::None
    }

    /// #679: did the **last** call REACH the service and still produce nothing usable?
    ///
    /// The distinction [`crate::judge::JudgeCall`] adds, surfaced to the caller that only receives
    /// `Option`: `None` alone cannot say whether the judge was unreachable or answered with a reply
    /// that carried no verdict (a reasoning model spending its whole budget before emitting a
    /// content token — `finish_reason=length`, `content=null`).
    ///
    /// A default of `false` keeps every fake, wrapper and test double honest: a transport that does
    /// not track this is treated as **unreachable**, which is the pre-#679 behaviour and the safe
    /// direction (never silently claiming an answer that was not produced).
    fn reply_was_unusable(&self) -> bool {
        false
    }

    /// **#278**: WHY the last call produced no verdict, as a short token for the `reason=` field of
    /// the judge line.
    ///
    /// The bug this closes: an operator report showed `class=none outcome=unreachable ms=7` on 18 of
    /// 21 calls, which says a call failed fast and cannot say whether the judge was down or whether
    /// nothing was ever sent. Tracing it needed the source. A transport that knows (the live arm
    /// knows "no runtime", "spawn failed", "caller budget elapsed", "non-2xx") names it here; the
    /// default keeps every fake and test double honest by naming the honest unknown.
    fn failure_reason(&self) -> &'static str {
        "unknown"
    }
}

/// The **coarse class** of a judge endpoint, for the #661 per-call line.
///
/// Only the *kind* of transport, never the address it points at. The live HTTP arm logs its own
/// failures with `url={}` on its own sink; this type exists so that line is not duplicated on a
/// second, wider channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EndpointClass {
    /// The judge was reached over HTTP.
    Http,
    /// The judge ran as an in-process/child library transport.
    Library,
    /// The transport declares no class (a fake, a wrapper, or no judge at all).
    #[default]
    None,
}

impl EndpointClass {
    /// The wire token written into the line. Lowercase and coarse by construction.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Library => "library",
            Self::None => "none",
        }
    }
}

/// How one judge call ended, in the vocabulary #661 asked for.
///
/// The five variants are the operator's words (`answered`, `timed_out`, `unreachable`, `unusable`,
/// `skipped`), not the transport's `Option`.
///
/// **Why `unusable` is separate from `unreachable`** (MR review item 4): the transport answered, so
/// the call reached the judge and produced a value — it is just not a shape any caller can use (a
/// missing check, a probability that is not in `0.0..=1.0`). `unreachable` means nothing came back.
/// Collapsing the two into one word made "the judge is down" and "the judge answered nonsense" read
/// identically in the log, which is precisely the distinction an operator needs to fix either one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JudgeOutcome {
    /// The judge returned a usable answer.
    Answered,
    /// No answer arrived within the call's own budget.
    TimedOut,
    /// The call failed before the budget elapsed (no transport, non-2xx).
    Unreachable,
    /// The transport answered, but the answer was not a shape the caller could use (a missing
    /// value, or a probability outside `0.0..=1.0`). **Not** `answered`, and not `unreachable`:
    /// a usable channel carried an unusable answer.
    Unusable,
    /// Code decided the question without asking: a deterministic guard declined to pay for a model
    /// call.
    Skipped,
}

impl JudgeOutcome {
    /// The wire token written into the line.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Answered => "answered",
            Self::TimedOut => "timed_out",
            Self::Unreachable => "unreachable",
            Self::Unusable => "unusable",
            Self::Skipped => "skipped",
        }
    }

    /// Classify a call that *did* ask the transport, from its answer and the time it took.
    ///
    /// **The honest limit, stated rather than smoothed over:** [`JudgeTransport::judge`] returns an
    /// `Option`, and `None` collapses every failure — unreachable, non-2xx, timeout, unparsed shape —
    /// into one value. There is no status code at this seam to read. So `timed_out` is recognised by
    /// **elapsed time reaching the call's own budget**, and anything that failed faster is
    /// `unreachable`. That is a measurement, not a guess, but it cannot separate a non-2xx that took
    /// the full budget from a genuine timeout.
    #[must_use]
    pub fn classify(
        answered: bool,
        elapsed: std::time::Duration,
        budget: std::time::Duration,
    ) -> Self {
        match answered {
            true => Self::Answered,
            false if elapsed >= budget => Self::TimedOut,
            false => Self::Unreachable,
        }
    }
}

/// Budget for the **one startup round-trip** (#454): a cold child spawn plus the model's first
/// answer fits, while a dead judge is not a session-long stall.
///
/// # One window with the child's own bound (#735)
///
/// The effective cold window is `min(this, the child's spawn_timeout_ms)`, evaluated by
/// [`crate::judge_child::LibraryTransport::judge`]. Before #735 this was an independent 20 s
/// literal and the child side another, so the window was the *smaller* of two numbers that had to
/// be raised together — raising either alone changed nothing. Both now derive from the one
/// constant [`crate::judge_child::JUDGE_COLD_WINDOW_MS`] (60 s), so they cannot drift apart again.
///
/// It is raise-or-tighten per session through `JACK_JUDGE_COLD_TIMEOUT_MS`
/// ([`crate::judge_child::cold_window_ms_from`]): a deployment that measures a longer cold load
/// widens both sides at once, and one that owes a shorter bound narrows both.
pub const STARTUP_SMOKE_TIMEOUT_MS: u64 = crate::judge_child::JUDGE_COLD_WINDOW_MS;

/// The startup health of the session's judge (#454).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum JudgeHealth {
    /// The arm was not probed at startup. The HTTP judge's per-call path already names every
    /// failure on the same sink, and a startup network probe would tax every session.
    #[default]
    NotProbed,
    /// One real round-trip at startup produced a calibrated verdict.
    Available,
    /// The startup round-trip produced nothing. The reason is also written **loudly** to Jack's
    /// own log path, so an unavailable judge is never a silent fail-open.
    Unavailable(String),
}

/// The known yes/no question the startup smoke asks (#454). The ANSWER is irrelevant — a calibrated
/// verdict proves the transport answers, and `None` proves it does not.
#[must_use]
pub fn startup_smoke_check() -> (Value, BTreeMap<String, YesNoCheck>) {
    let mut checks = BTreeMap::new();
    checks.insert(
        "smoke".to_string(),
        YesNoCheck::new(
            "Is this startup reachability check answerable?",
            "the context states this is a reachability check that should be answered yes",
            "the context does not state this is a reachability check",
        ),
    );
    (
        json!({
            "kind": "startup-smoke",
            "statement": "This is a reachability check that should be answered yes.",
        }),
        checks,
    )
}

/// Run ONE real judge round-trip at session startup and report the judge's health (#454).
///
/// A judge that cannot answer must never fail open **silently**: the failure is written loudly to
/// Jack's own log path (`sink`), naming the judge UNAVAILABLE, and returned as
/// [`JudgeHealth::Unavailable`]. A `None` sink (debug off) still changes the returned health — the
/// CLI surfaces that reason on its pre-screen line — so the failure has a witness either way.
#[must_use]
pub fn startup_smoke(
    transport: &dyn JudgeTransport,
    sink: Option<&std::path::Path>,
    timeout_ms: u64,
) -> JudgeHealth {
    let (context, checks) = startup_smoke_check();
    // #696 item 2: the caller's ceiling, still bounded by the session deadline when that is armed.
    // Off, `ms` is the caller's number untouched and the lines below read exactly as before.
    let budget = JudgeBudget::from_env(timeout_ms);
    let timeout_ms = budget.ms;
    let verdict = budget.run("startup-smoke", |ms| {
        transport.judge(&context, &checks, Some(Effort::High), ms)
    });
    if verdict
        .as_ref()
        .is_some_and(|verdict| verdict.get("smoke").is_some())
    {
        crate::debug::emit(
            sink,
            &format!("[hunch] startup smoke: judge AVAILABLE (one round-trip, {timeout_ms} ms)\n"),
        );
        return JudgeHealth::Available;
    }
    let reason = format!(
        "the startup smoke asked one known yes/no and got no calibrated verdict within \
         {timeout_ms} ms"
    );
    crate::debug::emit(
        sink,
        &format!("[hunch] STARTUP SMOKE FAILED: judge UNAVAILABLE — {reason}\n"),
    );
    JudgeHealth::Unavailable(reason)
}

/// Per-session judge counters (#454). Emitted as ONE debug line when the last handle drops — the
/// session's end — so a silently dead judge reads as `calls=0 verdicts=0` rather than "nothing
/// happened" (#455 needs that baseline). Cheap: two relaxed atomics per call, and ONE line per
/// session, never per-call spam.
///
/// `calls` counts every call that reached the transport (an errored call still counts);
/// `verdicts` counts only those that returned a calibrated, non-null verdict. That distinction is
/// the signal: `calls>0 verdicts=0` means "called and always erred", while `calls=0` means "never
/// called".
#[cfg(any(feature = "live-transport", test))]
pub(crate) struct JudgeStats {
    calls: AtomicU64,
    verdicts: AtomicU64,
    sink: Option<std::path::PathBuf>,
}

#[cfg(any(feature = "live-transport", test))]
impl JudgeStats {
    fn new(sink: Option<std::path::PathBuf>) -> Self {
        Self {
            calls: AtomicU64::new(0),
            verdicts: AtomicU64::new(0),
            sink,
        }
    }

    /// One call reached the transport; `answered` says whether it produced a non-null verdict.
    fn record(&self, answered: bool) {
        self.calls.fetch_add(1, Ordering::Relaxed);
        if answered {
            self.verdicts.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// The current counts, for tests and diagnostics.
    #[cfg(test)]
    fn counts(&self) -> (u64, u64) {
        (
            self.calls.load(Ordering::Relaxed),
            self.verdicts.load(Ordering::Relaxed),
        )
    }
}

/// The one line a session writes for its judge counters (#454). Field names are stable for the
/// #455 A/B baseline: `calls` and `verdicts`.
#[cfg(any(feature = "live-transport", test))]
fn judge_counters_line(calls: u64, verdicts: u64) -> String {
    format!("[hunch] judge counters: calls={calls} verdicts={verdicts}\n")
}

#[cfg(any(feature = "live-transport", test))]
impl Drop for JudgeStats {
    fn drop(&mut self) {
        crate::debug::emit(
            self.sink.as_deref(),
            &judge_counters_line(
                self.calls.load(Ordering::Relaxed),
                self.verdicts.load(Ordering::Relaxed),
            ),
        );
    }
}

/// Counts every judge call a session makes, then delegates to the real transport (#454). The
/// startup smoke deliberately runs on the INNER transport **before** this wrapper exists, so a
/// reachability probe never inflates the baseline.
#[cfg(any(feature = "live-transport", test))]
struct CountingTransport {
    inner: Arc<dyn JudgeTransport>,
    stats: Arc<JudgeStats>,
}

#[cfg(any(feature = "live-transport", test))]
impl JudgeTransport for CountingTransport {
    fn judge(
        &self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        let verdict = self.inner.judge(context, checks, effort, timeout_ms);
        self.stats.record(verdict.is_some());
        verdict
    }

    /// **#278**: delegate the class. This wrapper is the OUTERMOST transport on both arms
    /// (`live_thread_judge` wraps the library child and the HTTP transport in it), so leaving this to
    /// the trait default made every production judge line report `class=none` — the real endpoint
    /// class was masked exactly where an operator reads it. `none` is now only ever a genuinely
    /// unclassified transport.
    fn endpoint_class(&self) -> EndpointClass {
        self.inner.endpoint_class()
    }

    /// **#278**: and the same for the reached-but-unusable flag, which the stop gate reads to tell a
    /// dead network path from a judge that answered and carried no verdict.
    fn reply_was_unusable(&self) -> bool {
        self.inner.reply_was_unusable()
    }

    /// **#278**: and the reason token — masked here for the same reason the class was.
    fn failure_reason(&self) -> &'static str {
        self.inner.failure_reason()
    }
}

/// A transport that **never reaches a judge** — the floor when there is no HTTP client (no
/// `live-transport` feature) and in tests that want a fail-open judge. Every call is `None`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTransport;

impl JudgeTransport for NoTransport {
    fn judge(
        &self,
        _context: &Value,
        _checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        None
    }

    /// **#278**: `none` is the class of a judge that will never answer, and `no_transport` is the
    /// reason — a build with no `live-transport` feature, or a session whose judge resolved to this
    /// floor. Nothing is sent and nothing is even attempted, so it returns in microseconds; that is
    /// exactly the `outcome=unreachable ms=7` shape the operator reported. Naming it here is what
    /// stops such a run being traced back to the network.
    fn failure_reason(&self) -> &'static str {
        "no_transport"
    }
}

/// The **live** [`ThreadJudge`]: it answers the tier's two checks through a [`JudgeTransport`].
/// Fail-open throughout — a judge that cannot be reached makes every check `None`, so
/// [`crate::thread::observe_turn`] is a quiet no-op and the turn is never an error.
pub struct HttpThreadJudge {
    transport: Box<dyn JudgeTransport>,
}

impl HttpThreadJudge {
    /// A live judge over an injected transport. The real transport is [`live_thread_judge`]; tests
    /// inject a fake.
    #[must_use]
    pub fn new(transport: impl JudgeTransport + 'static) -> Self {
        Self {
            transport: Box::new(transport),
        }
    }

    /// A live judge over an **already-shared** transport (#443). The session builds one transport
    /// and every judge site — including this wrapper — borrows it, so the child stays singular.
    #[must_use]
    pub fn over(transport: Arc<dyn JudgeTransport>) -> Self {
        Self {
            transport: Box::new(SharedTransport(transport)),
        }
    }
}

/// An [`Arc`]-sharing adapter so [`HttpThreadJudge`]'s `Box<dyn JudgeTransport>` can hold a
/// transport the rest of the session also holds (#443). One child behind N handles.
struct SharedTransport(Arc<dyn JudgeTransport>);

impl JudgeTransport for SharedTransport {
    fn judge(
        &self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        self.0.judge(context, checks, effort, timeout_ms)
    }

    fn endpoint_class(&self) -> EndpointClass {
        self.0.endpoint_class()
    }

    /// **#278**: pass the reason token through; this adapter is on the path from every judge site
    /// to the live transport, so a default here would mask it exactly as the class was masked.
    fn reply_was_unusable(&self) -> bool {
        self.0.reply_was_unusable()
    }

    fn failure_reason(&self) -> &'static str {
        self.0.failure_reason()
    }
}

impl ThreadJudge for HttpThreadJudge {
    fn defines_objective(&self, turn_text: &str) -> Option<Objective> {
        let mut checks = BTreeMap::new();
        checks.insert("pin".to_string(), pin_check());
        checks.insert("switch".to_string(), switch_check());
        let context = json!({ "turn": turn_text });
        let budget = JudgeBudget::from_env(PIN_TIMEOUT_MS);
        let r = budget.run("objective", |ms| {
            self.transport
                .judge(&context, &checks, Some(Effort::High), ms)
        })?;
        // A judge that did not answer the pin check is a fail-open no-op: nothing is pinned.
        let pin_yes = *r.get("pin")?;
        // An unanswered switch check is treated as "no switch" — conservative: it never retires.
        let switch_yes = r.get("switch").copied().unwrap_or(0.0);
        objective_from_verdict(pin_yes, switch_yes, turn_text)
    }

    fn supersedes(&self, turn_text: &str, existing: &[Pin]) -> Option<Vec<String>> {
        if existing.is_empty() {
            return Some(Vec::new());
        }
        // One batched request: a check per pin over a shared context, so a full set rides one
        // cached prefix (ledger #228 row 9b10bec).
        let mut checks = BTreeMap::new();
        for p in existing {
            checks.insert(p.id.clone(), retire_check(&p.text));
        }
        let context = json!({ "turn": turn_text });
        let budget = JudgeBudget::from_env(RETIRE_TIMEOUT_MS);
        let r = budget.run("retire", |ms| {
            self.transport.judge(&context, &checks, None, ms)
        })?;
        Some(retired_from_verdicts(&r, existing))
    }

    /// Check 3 (groups mode, #221 slice 8): one binary classify of the pinnable turn. `Some(true)`
    /// when the head check reaches [`JUDGE_BAR`], `Some(false)` when it is answered below the bar, and
    /// `None` — fail toward objective — when the judge is unreachable or does not answer the check.
    fn classify_head(&self, turn_text: &str) -> Option<bool> {
        let mut checks = BTreeMap::new();
        checks.insert("head".to_string(), head_check());
        let context = json!({ "turn": turn_text });
        let budget = JudgeBudget::from_env(PIN_TIMEOUT_MS);
        let r = budget.run("head-classify", |ms| {
            self.transport
                .judge(&context, &checks, Some(Effort::High), ms)
        })?;
        Some(*r.get("head")? >= JUDGE_BAR)
    }
}

/// The real transport: it `block_on`s [`crate::judge::judge_yes_no`] on a private runtime.
#[cfg(feature = "live-transport")]
struct LiveTransport {
    cfg: JudgeConfig,
    rt: Option<Arc<tokio::runtime::Runtime>>,
    /// #679: set by the last call when the service answered but the reply carried no usable verdict.
    /// Read through [`JudgeTransport::reply_was_unusable`] so the stop gate can name the failure
    /// "reply unusable" instead of "unreachable".
    last_unusable: Arc<std::sync::atomic::AtomicBool>,
    /// **#278**: which early return the last call took, as a [`NoAnswer`] index. The reported bug was
    /// a 7 ms `outcome=unreachable`, and the whole answer ("nothing was ever sent") lived only in
    /// this source: every `None` here is a DIFFERENT defect with a different fix, and the log could
    /// not tell them apart.
    last_reason: Arc<std::sync::atomic::AtomicU8>,
}

/// **#278**: the ways [`LiveTransport::judge`] returns `None` without the judge ever answering, and
/// the `reason=` token each one writes.
///
/// Proved by the code: `NoRuntime` and `SpawnFailed` return before any request exists, so they are
/// the shapes a fast `unreachable` really means; `CallerBudget` is the outer backstop; `NoReply` and
/// `UnusableReply` come back from the call itself.
#[cfg(feature = "live-transport")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoAnswer {
    NoRuntime,
    SpawnFailed,
    CallerBudget,
    NoReply,
    UnusableReply,
    /// #468: the key was withheld — cleartext `http://` to a host that is neither loopback nor
    /// private, so nothing was sent. The operator's fix is the URL, not the network.
    KeyWithheld,
}

#[cfg(feature = "live-transport")]
impl NoAnswer {
    const fn token(self) -> &'static str {
        match self {
            // No private runtime could be built: the judge is configured but cannot run at all.
            Self::NoRuntime => "no_runtime",
            // The judgement thread would not start.
            Self::SpawnFailed => "spawn_failed",
            // The caller's own deadline elapsed; the judgement thread is still parked.
            Self::CallerBudget => "caller_budget",
            // The call ran and nothing came back (refused, non-2xx, timeout, unparsed).
            Self::NoReply => "no_answer",
            // The call ran, was reached, and carried no usable verdict.
            Self::UnusableReply => "unusable_reply",
            // The key was withheld: cleartext http to a non-private host, nothing was sent.
            Self::KeyWithheld => "key_withheld",
        }
    }

    /// The reverse map for [`JudgeTransport::failure_reason`], which must return a `&'static str`.
    const fn from_index(index: u8) -> Self {
        match index {
            1 => Self::NoRuntime,
            2 => Self::SpawnFailed,
            3 => Self::CallerBudget,
            4 => Self::UnusableReply,
            5 => Self::KeyWithheld,
            _ => Self::NoReply,
        }
    }

    const fn index(self) -> u8 {
        match self {
            Self::NoReply => 0,
            Self::NoRuntime => 1,
            Self::SpawnFailed => 2,
            Self::CallerBudget => 3,
            Self::UnusableReply => 4,
            Self::KeyWithheld => 5,
        }
    }
}

/// Extra time the caller allows above `timeout_ms` before it stops waiting (#566).
///
/// The judged work reaches its own `timeout_ms` bound first — the client's request timeout — so in
/// the normal failure it is that inner bound that reports the failure, with its own message. The
/// caller's deadline is the outer backstop for the case the inner one cannot cover: a runtime that
/// never polls the timer at all.
#[cfg(feature = "live-transport")]
const CALLER_GRACE_MS: u64 = 250;

#[cfg(feature = "live-transport")]
impl JudgeTransport for LiveTransport {
    fn reply_was_unusable(&self) -> bool {
        self.last_unusable.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// **#278**: which branch the last call took, as the `reason=` token.
    fn failure_reason(&self) -> &'static str {
        NoAnswer::from_index(self.last_reason.load(std::sync::atomic::Ordering::SeqCst)).token()
    }

    fn judge(
        &self,
        context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        effort: Option<Effort>,
        timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        // #443: the HTTP arm reports to `--debug` in the same shape as the library arm, so a run
        // names its judge's verdict or its failure whichever mode is in force. `None` sink (no
        // `--debug`) does no I/O.
        let Some(rt) = self.rt.as_ref() else {
            // #278: NOTHING is sent on this path — the transport has no runtime at all. An
            // `outcome=unreachable` here would blame the network for a local defect.
            self.last_reason.store(
                NoAnswer::NoRuntime.index(),
                std::sync::atomic::Ordering::SeqCst,
            );
            emit_judge(&self.cfg.mode, "verdict: unavailable (no runtime)");
            return None;
        };
        // #566: the deadline has to be the CALLER's, not the runtime's. `timeout_ms` used to reach
        // only the client's `.timeout(...)`, which is a tokio timer — and a timer cannot fire on a
        // runtime whose core is not being polled (a blocking call inside the future freezes it).
        // That is why `DEFAULT_JUDGE_TIMEOUT_MS` never fired and the turn simply never came back.
        // Driving the judgement on its own thread and waiting here with a plain OS timeout means
        // the caller always returns, whatever the runtime is doing.
        let (tx, rx) = std::sync::mpsc::channel();
        let transport_rt = Arc::clone(rt);
        let cfg = self.cfg.clone();
        let context = context.clone();
        let checks_owned = checks.clone();
        let last_unusable = Arc::clone(&self.last_unusable);
        // #278: the judgement thread runs on its own and records the class it took, so the
        // `last_reason` atomic it writes has to be cloned into the closure like `last_unusable`.
        let last_reason = Arc::clone(&self.last_reason);
        let spawned = std::thread::Builder::new()
            .name("jack-judge-call".to_string())
            .spawn(move || {
                // #679: drive the CLASSIFIED call, so "reached but unusable" survives to the caller
                // that only sees `Option`. `judge_yes_no` remains the same trip through the wire.
                let outcome = transport_rt.block_on(crate::judge::judge_yes_no_outcome(
                    &context,
                    &checks_owned,
                    &cfg,
                    effort,
                    timeout_ms,
                ));
                match &outcome {
                    crate::judge::JudgeCall::Unusable => {
                        last_unusable.store(true, std::sync::atomic::Ordering::SeqCst);
                        // #278: the call ran and was REACHED — a defect in the reply, not the wire.
                        last_reason.store(
                            NoAnswer::UnusableReply.index(),
                            std::sync::atomic::Ordering::SeqCst,
                        );
                    }
                    crate::judge::JudgeCall::Unreachable => {
                        last_unusable.store(false, std::sync::atomic::Ordering::SeqCst);
                        // #278: the call ran and nothing came back.
                        last_reason.store(
                            NoAnswer::NoReply.index(),
                            std::sync::atomic::Ordering::SeqCst,
                        );
                    }
                    // #468: the key was withheld and NOTHING was sent. Its own reason token, so
                    // the operator is sent to the URL rather than to the network.
                    crate::judge::JudgeCall::KeyWithheld => {
                        last_unusable.store(false, std::sync::atomic::Ordering::SeqCst);
                        last_reason.store(
                            NoAnswer::KeyWithheld.index(),
                            std::sync::atomic::Ordering::SeqCst,
                        );
                    }
                    crate::judge::JudgeCall::Answered(_) => {
                        last_unusable.store(false, std::sync::atomic::Ordering::SeqCst);
                    }
                }
                let verdict = match outcome {
                    crate::judge::JudgeCall::Answered(map) => Some(map),
                    crate::judge::JudgeCall::Unusable
                    | crate::judge::JudgeCall::Unreachable
                    | crate::judge::JudgeCall::KeyWithheld => None,
                };
                // The receiver is gone when the caller gave up; the verdict is simply dropped.
                let _ = tx.send(verdict);
            });
        let verdict = match spawned {
            Err(_) => {
                // #278: again, nothing was sent — the thread would not start.
                self.last_reason.store(
                    NoAnswer::SpawnFailed.index(),
                    std::sync::atomic::Ordering::SeqCst,
                );
                emit_judge(
                    &self.cfg.mode,
                    "verdict: FAILED (could not start the judgement thread)",
                );
                return None;
            }
            Ok(_) => match rx.recv_timeout(
                std::time::Duration::from_millis(timeout_ms)
                    .saturating_add(std::time::Duration::from_millis(CALLER_GRACE_MS)),
            ) {
                Ok(verdict) => verdict,
                Err(_) => {
                    // #278: the request may well be outstanding; what elapsed is the CALLER's
                    // budget, which is a different fix from a refused connection.
                    self.last_reason.store(
                        NoAnswer::CallerBudget.index(),
                        std::sync::atomic::Ordering::SeqCst,
                    );
                    emit_judge(
                        &self.cfg.mode,
                        &format!(
                            "verdict: FAILED (no reply within the caller budget of {} ms; the \
                             judgement thread is still parked) checks={} mode={} url={}",
                            timeout_ms.saturating_add(CALLER_GRACE_MS),
                            checks.keys().cloned().collect::<Vec<_>>().join(","),
                            self.cfg.mode.as_str(),
                            self.cfg.url
                        ),
                    );
                    return None;
                }
            },
        };
        match &verdict {
            Some(verdict) => {
                let answered = verdict
                    .iter()
                    .map(|(id, p)| format!("{id}={p:.2}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                emit_judge(
                    &self.cfg.mode,
                    &format!("verdict: mode={} {answered}", self.cfg.mode.as_str()),
                );
            }
            None => emit_judge(
                &self.cfg.mode,
                &format!(
                    "verdict: FAILED (unreachable judge / unmatched reply) after {timeout_ms} ms \
                     checks={} mode={} url={}",
                    checks.keys().cloned().collect::<Vec<_>>().join(","),
                    self.cfg.mode.as_str(),
                    self.cfg.url
                ),
            ),
        }
        verdict
    }

    fn endpoint_class(&self) -> EndpointClass {
        EndpointClass::Http
    }
}

/// #443: route one line to the session's debug sink, or drop it when debug is off. Fail-open, like
/// every other diagnostic on the turn path. The HTTP transport spawns no child, so it needs none of
/// the library arm's spawn/verdict distinction.
#[cfg(feature = "live-transport")]
fn emit_judge(_mode: &crate::judge::JudgeMode, line: &str) {
    crate::debug::emit(
        crate::debug::sink().as_deref(),
        &format!("[hunch] {line}\n"),
    );
}

/// A `tokio::runtime::Runtime` may **not** be dropped from within an async context: its
/// blocking-pool shutdown cannot block there and tokio panics ("Cannot drop a runtime in a context
/// where blocking is not allowed"). The judge lives on the `Agent`, which is dropped at process
/// teardown *inside* the session's own `#[tokio::main]` runtime — so the private runtime must be
/// handed off to a plain thread, where no runtime is ambient, to be dropped there. Off the async
/// path (a unit test, the dedicated tier thread) the drop is direct.
#[cfg(feature = "live-transport")]
impl Drop for LiveTransport {
    fn drop(&mut self) {
        let Some(rt) = self.rt.take() else { return };
        if tokio::runtime::Handle::try_current().is_ok() {
            let _ = std::thread::Builder::new()
                .name("jack-judge-rt-drop".to_string())
                .spawn(move || drop(rt));
        } else {
            drop(rt);
        }
    }
}

/// The **session's shared judge transport** (#443): the one `Arc` every judge site in a session
/// holds, so the session runs **one** Hunch child instead of one per call site.
///
/// # The defect this exists to fix
///
/// Measured 2026-11-02: each Jack session started up to three `hunch.pyz` children, ~53 MB each,
/// and a laptop with three lanes held seven. Each call to [`live_judge_transport_with_model`] /
/// [`live_thread_judge_with_model`] built its own [`LibraryTransport`], and a transport owns a
/// child. Hunch keeps no per-check state and the child already serializes calls (one request in
/// flight behind a mutex), so **one child can serve every judge site**: thread judge, sufficiency
/// judge, auto-dispatch, the report-back gate, and the deferred `find_tools` path.
///
/// # How it is shared
///
/// Construct it **once per session**, then [`clone`](Clone::clone) the handle to each arming call —
/// `Arc` makes the clones cheap and keeps the child singular, which is also why the mode-select
/// dispatch runs once (a second dispatch could disagree with the first if the environment changed).
/// The child is killed when the **last** clone drops, not before.
#[cfg(feature = "live-transport")]
#[derive(Clone)]
pub struct SessionJudge {
    /// The provider-agnostic transport, shared. `Arc<dyn …>` rather than a concrete
    /// [`LibraryTransport`] so a session on the HTTP arm shares a transport of the same shape.
    transport: Arc<dyn JudgeTransport>,
    /// The same transport as a [`ThreadJudge`](crate::thread::ThreadJudge), for the active-thread
    /// tier, which takes the wrapper rather than the raw transport. `None` when the session has no
    /// judge at all (no `live-transport` build, or no usable provision) — an absent judge, which is
    /// the documented fail-open floor.
    thread: Option<Arc<dyn ThreadJudge + Send + Sync>>,
    /// The mode the session resolved, for the `--debug` line and for tests. `None` when the judge is
    /// absent.
    mode: Option<crate::judge::JudgeMode>,
    /// The startup smoke's verdict (#454). The library arm probes once at resolution; the HTTP arm
    /// is [`JudgeHealth::NotProbed`].
    health: JudgeHealth,
    /// #679: whether a judge was actually **configured** for this session — a selector named by the
    /// environment (see [`JudgeConfig::configured`]) or an installed library child beside the
    /// binary (#272). `false` means the session resolves a transport only because the gate wants
    /// one: no authority was ever named, so a missing verdict is #649's "no judge is armed"
    /// refusal and never #679's "a configured judge failed" degrade.
    ///
    /// This is the distinction the two CI jobs exposed: with the gate ON by default and no
    /// `JACK_JUDGE_*` named, the gate still built a transport (pointed at the loopback default) and
    /// the stop gate read that transport's silence as a *broken configured judge*, concluding
    /// turns that used to be refused.
    configured: bool,
    // #454: the per-session judge counters are NOT held here. They ride the `CountingTransport`
    // that both fields above already keep alive, so `JudgeStats::drop` still emits its one
    // session-end line from the last transport clone. A field here would be a second owner that
    // nothing reads — #497 removed it.
}

#[cfg(feature = "live-transport")]
impl SessionJudge {
    /// Resolve the session's judge **once**: pick the mode, build the transport, and wrap it in the
    /// shapes the call sites need. This is the only place a [`LibraryTransport`] is constructed for
    /// a session.
    ///
    /// `session_model` (#272) rides into the managed config FILE, but **only** when
    /// `JACK_JUDGE_MODEL` names no model; `debug_sink` (#443) is where each verdict and each failure
    /// is reported.
    ///
    /// **#731 (B) was tried here and REVERTED.** The proposal was to stop passing `session_model`
    /// so the driver's `--model` could never reach the judge. That is wrong, and `bundle-session-smoke`
    /// arm 6 is what proves it: #272 measured that a managed file with **no** model makes the child
    /// yield no constrained call at all (0 `JUDGED` lines), so passing `None` does not "leave the
    /// judge on its own model" — it leaves the shipped default judge with no model, and every
    /// install that has not set `JACK_JUDGE_MODEL` loses its judge. The UAT symptom this was meant
    /// to fix (`judge UNAVAILABLE — got no calibrated verdict`) has the same shape as a model-less
    /// child, so the two were confusable; the actual remedy is the documented one, an explicit
    /// `JACK_JUDGE_MODEL` naming a non-reasoning model. Keep the #272 behaviour: the operator's
    /// override wins, and only an unset override falls back to the session's model.
    #[must_use]
    pub fn resolve(
        cfg: JudgeConfig,
        provision: crate::judge_child::JudgeProvision,
        session_model: Option<&str>,
        debug_sink: Option<std::path::PathBuf>,
    ) -> Self {
        let mode = effective_mode(&cfg, &provision);
        if mode == crate::judge::JudgeMode::Library && provision.is_available() {
            // #681: the managed config is REWRITTEN on every spawn, so a file the agent's UID cannot
            // write fails that write with EACCES — and the fail-open judge turned the failure into a
            // silent session-wide outage, visible only as a `config-write` line on a `--debug` sink
            // that nothing reads. Probe it HERE, at startup, and name the file and the OS error.
            // The probe runs before the smoke on purpose: with an unwritable file the spawn cannot
            // succeed, so the smoke's generic "no calibrated verdict" reason would mask the cause.
            let write_failure = provision.managed_config.as_deref().and_then(|path| {
                crate::judge_child::managed_config_writable(path)
                    .err()
                    .map(|err| crate::judge_child::managed_config_write_reason(path, &err))
            });
            if let Some(reason) = write_failure.as_deref() {
                crate::debug::emit(
                    debug_sink.as_deref(),
                    &format!("[hunch] STARTUP: judge UNAVAILABLE — {reason}\n"),
                );
            }
            // #735: one resolved cold window drives BOTH timers. The effective cold window is
            // `min(caller budget, child spawn bound)`, so raising only one side does nothing —
            // the resolved value has to reach the startup smoke's budget AND the child's own
            // spawn bound for a raise (or a tighten) to actually take effect. Resolved once here,
            // so the two can never disagree for the life of the session.
            let cold_window_ms = crate::judge_child::cold_window_ms_from_env();
            let library = crate::judge_child::LibraryTransport::new(cfg, provision)
                .with_session_model(session_model)
                .with_debug_sink(debug_sink.clone())
                .with_spawn_timeout_ms(cold_window_ms);
            let shared: Arc<dyn JudgeTransport> = Arc::new(library);
            // #454: the library child's stderr is nulled, so a broken child used to be
            // indistinguishable from a healthy one. One real round-trip at startup names the
            // judge's health and logs a failure loudly on Jack's own sink. #681: an unwritable
            // managed config already named its cause, so the smoke is skipped rather than spending
            // a round-trip to reach the same conclusion with a less specific reason.
            let health = match write_failure {
                Some(reason) => JudgeHealth::Unavailable(reason),
                None => startup_smoke(shared.as_ref(), debug_sink.as_deref(), cold_window_ms),
            };
            // #454: count the session's real judge calls AFTER the smoke, so the reachability
            // probe never inflates the #455 baseline.
            let stats = Arc::new(JudgeStats::new(debug_sink.clone()));
            let transport: Arc<dyn JudgeTransport> = Arc::new(CountingTransport {
                inner: shared,
                stats: Arc::clone(&stats),
            });
            let thread: Arc<dyn ThreadJudge + Send + Sync> =
                Arc::new(HttpThreadJudge::over(Arc::clone(&transport)));
            return Self {
                transport,
                thread: Some(thread),
                mode: Some(mode),
                health,
                configured: true,
            };
        }
        // The HTTP arm (or no live transport at all): one private runtime behind one transport,
        // shared exactly the same way, so the mode policy here matches the single-call helpers.
        // No startup probe: its per-call path already writes every failure to the same sink, and a
        // network probe at boot would tax every session (#454).
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()
            .map(Arc::new);
        // #679: read the flag before `cfg` is moved into the transport below.
        let configured = cfg.configured;
        let shared: Arc<dyn JudgeTransport> = Arc::new(LiveTransport {
            cfg,
            rt,
            last_unusable: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            // #278: 0 == `NoReply`, the default shape until a call says otherwise.
            last_reason: Arc::new(std::sync::atomic::AtomicU8::new(0)),
        });
        // #454: the HTTP arm is counted too, so a dead service reads as calls>0/verdicts=0.
        let stats = Arc::new(JudgeStats::new(debug_sink));
        let transport: Arc<dyn JudgeTransport> = Arc::new(CountingTransport {
            inner: shared,
            stats: Arc::clone(&stats),
        });
        let thread: Arc<dyn ThreadJudge + Send + Sync> =
            Arc::new(HttpThreadJudge::over(Arc::clone(&transport)));
        Self {
            transport,
            thread: Some(thread),
            mode: Some(mode),
            health: JudgeHealth::NotProbed,
            configured,
        }
    }

    /// The session's transport, for every site that takes a raw [`JudgeTransport`] (auto-dispatch,
    /// the verification gate, the report-back gate, the sufficiency judge, the deferred path).
    #[must_use]
    pub fn transport(&self) -> Arc<dyn JudgeTransport> {
        Arc::clone(&self.transport)
    }

    /// #679: was a judge **armed** for this session — a named selector, an installed child, or (since
    /// #278) the session's own main route when a model is named?
    ///
    /// The verification gate arms its transport from this: a session with no configured judge must
    /// keep #649's "no judge is armed" refusal, not conclude the turn as though a configured judge
    /// had failed. Callers that install a judge explicitly (`Agent::with_verify_judge`) are
    /// unaffected — naming a transport IS configuring one.
    #[must_use]
    pub fn configured(&self) -> bool {
        self.configured
    }

    /// The session's judge as the active-thread tier's [`ThreadJudge`](crate::thread::ThreadJudge).
    #[must_use]
    pub fn thread_judge(&self) -> Option<Arc<dyn ThreadJudge + Send + Sync>> {
        self.thread.clone()
    }

    /// The mode the session resolved, for diagnostics and tests.
    #[must_use]
    pub fn mode(&self) -> Option<crate::judge::JudgeMode> {
        self.mode
    }

    /// The startup smoke's verdict (#454). The library arm probes once at resolution; the HTTP arm
    /// is [`JudgeHealth::NotProbed`], because its per-call path already names every failure.
    #[must_use]
    pub fn health(&self) -> &JudgeHealth {
        &self.health
    }

    /// Why the judge is unavailable, if the startup smoke failed (#454). The same reason was
    /// already written loudly to Jack's log.
    #[must_use]
    pub fn unavailable_reason(&self) -> Option<&str> {
        match &self.health {
            JudgeHealth::Unavailable(reason) => Some(reason),
            _ => None,
        }
    }
}

/// Without `live-transport` a session has no judge: every accessor is the fail-open floor, so the
/// caller needs no feature gate of its own (#443 — the same shape as the single-call helpers).
#[cfg(not(feature = "live-transport"))]
#[derive(Clone, Default)]
pub struct SessionJudge;

#[cfg(not(feature = "live-transport"))]
impl SessionJudge {
    /// A session with no judge — absence is fail-open (`None` on every check).
    #[must_use]
    pub fn resolve(
        _cfg: JudgeConfig,
        _provision: crate::judge_child::JudgeProvision,
        _session_model: Option<&str>,
        _debug_sink: Option<std::path::PathBuf>,
    ) -> Self {
        Self
    }

    /// Absent: every check fails open.
    #[must_use]
    pub fn transport(&self) -> Arc<dyn JudgeTransport> {
        Arc::new(NoTransport)
    }

    /// #679: a build without a live transport has no judge to configure.
    #[must_use]
    pub fn configured(&self) -> bool {
        false
    }

    /// Absent: the tier is a quiet no-op.
    #[must_use]
    pub fn thread_judge(&self) -> Option<Arc<dyn ThreadJudge + Send + Sync>> {
        None
    }

    /// Absent: no mode resolved.
    #[must_use]
    pub fn mode(&self) -> Option<crate::judge::JudgeMode> {
        None
    }

    /// Absent: nothing was probed (#454).
    #[must_use]
    pub fn health(&self) -> &JudgeHealth {
        &JudgeHealth::NotProbed
    }

    /// Absent: no startup smoke ran, so there is no unavailable reason. A missing judge is an
    /// explicit build/feature absence, not a silent failure (#454).
    #[must_use]
    pub fn unavailable_reason(&self) -> Option<&str> {
        None
    }
}

/// The **live** judge wired to the real client: a [`HttpThreadJudge`] whose transport `block_on`s
/// [`crate::judge::judge_yes_no`]. Returns `None`-safe results exactly like the client.
///
/// **Run this off the session's async runtime.** The tier is fire-and-forget off the turn path, so
/// the call site is a `spawn_blocking` (or a dedicated thread); `block_on` from inside the session's
/// own runtime would panic. Without the `live-transport` feature there is no HTTP client, so
/// [`crate::judge::judge_yes_no`] is already absent and every check here is fail-open `None`.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn live_thread_judge(cfg: JudgeConfig) -> HttpThreadJudge {
    live_thread_judge_with(cfg, crate::judge_child::JudgeProvision::from_env())
}

/// [`live_thread_judge`] with the child provision supplied explicitly, so the mode dispatch is
/// testable without reading the process environment.
///
/// **Run this off the session's async runtime** for the HTTP arm (its transport `block_on`s a
/// private runtime).
/// The mode actually used (#272): an explicit [`JudgeConfig::mode`] wins; otherwise an installed
/// judge child selects [`JudgeMode::Library`], and its absence leaves the fail-safe
/// [`JudgeMode::Http`]. Without the second rule an install that ships `bin/jack-hunch` +
/// `etc/jack/judge-managed.json` would only use it if the user exported a knob — the product's own
/// wiring would be inert.
#[cfg(feature = "live-transport")]
fn effective_mode(
    cfg: &JudgeConfig,
    provision: &crate::judge_child::JudgeProvision,
) -> crate::judge::JudgeMode {
    if cfg.mode_explicit {
        cfg.mode
    } else if provision.is_available() {
        crate::judge::JudgeMode::Library
    } else {
        crate::judge::JudgeMode::Http
    }
}

/// [`live_thread_judge`] with the child provision supplied explicitly, so the mode dispatch is
/// testable without reading the process environment (#272).
///
/// **Run this off the session's async runtime** for the HTTP arm (its transport `block_on`s a
/// private runtime).
#[cfg(feature = "live-transport")]
#[must_use]
pub fn live_thread_judge_with(
    cfg: JudgeConfig,
    provision: crate::judge_child::JudgeProvision,
) -> HttpThreadJudge {
    live_thread_judge_with_model(cfg, provision, None)
}

/// [`live_thread_judge_with`] that also carries the **session's** configured model (#272), so the
/// library child's managed file names a model when `JACK_JUDGE_MODEL` did not. File-only: the HTTP
/// arm ignores it entirely. An explicit [`JudgeConfig::model`] always wins.
///
/// **Run this off the session's async runtime** for the HTTP arm (its transport `block_on`s a
/// private runtime).
#[cfg(feature = "live-transport")]
#[must_use]
pub fn live_thread_judge_with_model(
    cfg: JudgeConfig,
    provision: crate::judge_child::JudgeProvision,
    session_model: Option<&str>,
) -> HttpThreadJudge {
    // #443: one construction path. A session shares ONE transport via [`SessionJudge`]; this
    // single-call helper builds a transport for a caller that has no session to share it in, and
    // wraps that same transport — so the two can never diverge in mode selection.
    let shared = SessionJudge::resolve(cfg, provision, session_model, None).transport();
    HttpThreadJudge::over(shared)
}

/// Without the `live-transport` feature there is no HTTP client, so the live judge is simply
/// **absent** — every check fails open to `None` and the tier is a quiet no-op. The transport never
/// reaches a judge, but it is still a valid [`ThreadJudge`], so callers need no feature gate of their
/// own.
#[cfg(not(feature = "live-transport"))]
#[must_use]
pub fn live_thread_judge(_cfg: JudgeConfig) -> HttpThreadJudge {
    HttpThreadJudge::new(NoTransport)
}

/// Without the `live-transport` feature the live judge is **absent**, whatever the provision says:
/// absence is fail-open (`None` on every check).
#[cfg(not(feature = "live-transport"))]
#[must_use]
pub fn live_thread_judge_with(
    _cfg: JudgeConfig,
    _provision: crate::judge_child::JudgeProvision,
) -> HttpThreadJudge {
    HttpThreadJudge::new(NoTransport)
}

/// Without `live-transport` there is no client to carry a session model to, so this is the same
/// fail-open [`NoTransport`] as [`live_thread_judge_with`] (#272).
#[cfg(not(feature = "live-transport"))]
#[must_use]
pub fn live_thread_judge_with_model(
    _cfg: JudgeConfig,
    _provision: crate::judge_child::JudgeProvision,
    _session_model: Option<&str>,
) -> HttpThreadJudge {
    HttpThreadJudge::new(NoTransport)
}

/// The **live** judge transport for the report-back gate (#223): the same mode→transport policy as
/// [`live_thread_judge`], but returned as the raw [`JudgeTransport`] the gate drives directly — its
/// question is a one-off content read ([`did_report_back`]), not an objective judgement, so it does
/// not need the [`ThreadJudge`](crate::thread::ThreadJudge) wrapper.
///
/// **Run this off the session's async runtime** (the gate spawns a dedicated thread): the live
/// transport `block_on`s its own runtime, which would panic inside a session's async runtime.
/// Fail-open by construction — with no provisioned judge child
/// ([`JudgeMode::Library`](crate::judge::JudgeMode)) or a build without the `live-transport`
/// feature this is [`NoTransport`], whose `judge` is always `None`.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn live_judge_transport(cfg: JudgeConfig) -> Box<dyn JudgeTransport> {
    live_judge_transport_with(cfg, crate::judge_child::JudgeProvision::from_env())
}

/// [`live_judge_transport`] with the child provision supplied explicitly, so the mode dispatch is
/// testable without reading the process environment.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn live_judge_transport_with(
    cfg: JudgeConfig,
    provision: crate::judge_child::JudgeProvision,
) -> Box<dyn JudgeTransport> {
    live_judge_transport_with_model(cfg, provision, None)
}

/// [`live_judge_transport_with`] that also carries the session's configured model (#272) for the
/// library child's managed file. File-only: the HTTP arm ignores it.
#[cfg(feature = "live-transport")]
#[must_use]
pub fn live_judge_transport_with_model(
    cfg: JudgeConfig,
    provision: crate::judge_child::JudgeProvision,
    session_model: Option<&str>,
) -> Box<dyn JudgeTransport> {
    // #443: the same single construction path as the wrapper. A caller that has a session should
    // hold one [`SessionJudge`] and hand `transport()` out instead of calling this per site.
    Box::new(SharedTransport(
        SessionJudge::resolve(cfg, provision, session_model, None).transport(),
    ))
}

/// Without the `live-transport` feature the gate's judge is simply **absent** — [`NoTransport`]
/// answers `None`, so the gate never fires (fail-open, byte-identical turn path).
#[cfg(not(feature = "live-transport"))]
#[must_use]
pub fn live_judge_transport(_cfg: JudgeConfig) -> Box<dyn JudgeTransport> {
    Box::new(NoTransport)
}

/// Without the `live-transport` feature the gate's judge is **absent**, whatever the provision
/// says: absence is fail-open (`None`), so the gate never fires.
#[cfg(not(feature = "live-transport"))]
#[must_use]
pub fn live_judge_transport_with(
    _cfg: JudgeConfig,
    _provision: crate::judge_child::JudgeProvision,
) -> Box<dyn JudgeTransport> {
    Box::new(NoTransport)
}

/// Without `live-transport` the gate's judge is absent whatever the session model says (#272).
#[cfg(not(feature = "live-transport"))]
#[must_use]
pub fn live_judge_transport_with_model(
    _cfg: JudgeConfig,
    _provision: crate::judge_child::JudgeProvision,
    _session_model: Option<&str>,
) -> Box<dyn JudgeTransport> {
    Box::new(NoTransport)
}

/// Whether the **report-back gate** is enabled (#223). **Default ON**: absent or empty is enabled;
/// only an explicit falsy value (`0`/`false`/`no`/`off`, case-insensitive) opts out. Pure over the
/// getter, so the default is testable with no environment.
#[must_use]
pub fn reportback_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    match get(jack_config::DYN_MEM_REPORTBACK_KEYS) {
        Some(v) if !v.trim().is_empty() => !crate::thread::falsy(Some(v.as_str())),
        _ => true,
    }
}

/// Whether the report-back gate is enabled, read from the process environment (#223).
#[must_use]
pub fn reportback_enabled() -> bool {
    reportback_enabled_from(jack_config::env_first_set)
}

/// The bar that turns a sufficiency probability into a verdict (#549).
///
/// **Deliberately NOT `JUDGE_BAR`** (`crates/jack-core/src/dispatch.rs`). That constant is the
/// report-back gate's bar for a different question — "did the model report its outcome" — and
/// borrowing a number tuned for one question to answer another is how the two silently drift
/// apart. They share a value today; they are not the same decision and must stay free to move
/// independently.
///
/// **The value is UNMEASURED.** No calibration exists in the tree for "how likely is this recalled
/// context to answer this cue". What this constant pins is the *direction*: high enough that a
/// false **sufficient** is rare, because a false sufficient lets Jack answer from cut context while
/// a false insufficient only keeps too much. A future calibration replaces this one number.
pub const SUFFICIENCY_BAR: f64 = 0.7;

/// The three outcomes of the sufficiency gate (#549), named once so the decision is a value rather
/// than an `if` repeated at each call site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SufficiencyVerdictKind {
    /// The recalled context can answer the cue — shedding is permitted.
    Sufficient,
    /// It cannot — keep the full context.
    Insufficient,
    /// Not measured (judge unreachable, timed out, or malformed) — keep the full context.
    Unmeasured,
}

/// Decide the gate's verdict from the judge's probability (#549).
///
/// **`None` is `Unmeasured`, and `Unmeasured` is NOT `Sufficient`.** That is the whole point of the
/// page: `None` means the check did not happen, and treating a check that did not happen as a pass
/// converts "we failed to verify" into "we verified it was fine" — the exact substitution the
/// context-window contract forbids. The cost is asymmetric and silent: a false sufficient lets the
/// model answer from context that was cut, and nothing downstream notices.
///
/// Pure, so both directions are testable with no network and no model call.
#[must_use]
pub fn sufficiency_verdict(p: Option<f64>, bar: f64) -> SufficiencyVerdictKind {
    match p {
        Some(p) if p >= bar => SufficiencyVerdictKind::Sufficient,
        Some(_) => SufficiencyVerdictKind::Insufficient,
        None => SufficiencyVerdictKind::Unmeasured,
    }
}

/// How far one **insufficient** verdict widens the live window, as a factor (#838).
///
/// One bounded step, deliberately: **2×** the tail cap. The verdict says the recalled context cannot
/// answer this cue, so more of the conversation has to ride verbatim — but the operator's
/// bounded-growth rule still holds, which is what a factor buys and "keep everything" does not.
/// [`widen_limits`] then caps the result well below the model window, so widening can never itself
/// become the over-window defect.
pub const WIDEN_FACTOR: usize = 2;

/// Whether a verdict permits the fold to commit (#549, **revised by #838: all three do**).
///
/// #549 read `Insufficient` and `Unmeasured` as "keep the full history". On a session long enough to
/// need folding that is unbounded, and it failed in production: a 212-message lane jumped to 1,660
/// messages and 760k tokens, and one session reached 1,048,577 tokens and was refused outright.
/// Keeping everything is not a context policy, it is the absence of one.
///
/// - `Sufficient` — fold at the session's own limits.
/// - `Insufficient` — fold too, at the **widened** limits ([`widen_limits`]).
/// - `Unmeasured` — fold at the session's own limits. A check that did not happen must not withhold
///   context: otherwise a judge that times out on every fold silently disables folding, which is
///   exactly what happened when the local judge was unloaded.
///
/// The distinction is not lost, it **moves**: it now decides *how wide* the kept window is instead of
/// *whether* anything is kept.
#[must_use]
pub fn verdict_permits_fold(_kind: SufficiencyVerdictKind) -> bool {
    true
}

/// The fold limits an **insufficient** verdict uses: the window widened by one bounded step (#838),
/// or `None` when it is already as wide as it may go.
///
/// Widening never **narrows**. The ceiling bounds growth only: a session whose own limits already
/// sit past it keeps them, so the judged verdict can only ever buy context, never spend it.
///
/// Two bounds apply, and both matter:
///
/// - **The output reserve is withheld first** (`min(model_max_output, window / 4)`). The reply has to
///   fit after the prompt; a request sized to the raw window is one the provider refuses on the
///   response side instead.
/// - **A quarter of what is left stays unspent.** The tail is not the whole request — the recalled
///   attachment, the read ledger, the memory blocks and the language directive all ride alongside it,
///   appended after the fold.
///
/// The trigger is floored at the widened tail cap for the reason
/// [`crate::dynmem::fold_limits_with_threshold`] gives: a trigger below the tail cap cannot free
/// anything, so the fold would re-fire every request and release nothing.
#[must_use]
pub fn widen_limits(
    limits: FoldLimits,
    window: usize,
    model_max_output: u32,
) -> Option<FoldLimits> {
    let window = if window == 0 {
        DEFAULT_CONTEXT_WINDOW
    } else {
        window
    };
    let reserve = usize::try_from(model_max_output)
        .unwrap_or(usize::MAX)
        .min(window / 4);
    let usable = window.saturating_sub(reserve);
    // The widest the tail may ever be: three quarters of the usable window.
    let ceiling = usable - usable / 4;
    // `.max(limits.*)` because the ceiling is a bound on GROWTH, not a re-baseline: a session
    // whose own limits already sit past it (a plant of 50k against a 20k window) must not be
    // narrowed by asking to widen. Both ends then hold: never above the ceiling, never below where
    // it already was.
    let tail_token_cap = (limits.tail_token_cap * WIDEN_FACTOR)
        .min(ceiling)
        .max(limits.tail_token_cap);
    // #838: the TRIGGER does not DOUBLE — only the tail cap widens by the factor. Widening the
    // trigger too was the defect this arm still carried: `budget` is what `should_virtualize` gates
    // on, so doubling it opened a dead band between the old and the new budget where the fold never
    // engaged at all and the request went out UNFOLDED, in full. Measured on a 32k window the band
    // was 16,000–18,000 history tokens (12.5% of the window) and at 200k it is 100,000–143,856
    // (~44k tokens), so the gate's most emphatic answer bought the *largest* possible request
    // exactly there — bounded growth turning into unbounded growth at the one point the verdict says
    // more context is needed. Keeping the trigger folds at the session's own engage point whatever
    // the verdict, and the verdict sizes what is kept beneath it: strictly more than `Sufficient`,
    // still a tail, never the history.
    //
    // The trigger can still move *down* to the floor, and must: a trigger below the widened cap
    // could not free anything, so the fold would re-fire on every request and release nothing — the
    // same reason the threshold ruler has it. That floor is the only way `budget` ever moves here,
    // which is what keeps it off the multiple that caused the band.
    let budget = limits.budget.max(tail_token_cap);
    (budget != limits.budget || tail_token_cap != limits.tail_token_cap).then_some(FoldLimits {
        budget,
        tail_count: limits.tail_count,
        tail_token_cap,
    })
}

/// Whether the **sufficiency gate** is enabled (#549). **Default OFF**: absent or empty is off, and
/// only an explicit truthy value arms it. Pure over the getter, so the default is testable with no
/// environment. See [`jack_config::DYN_MEM_SUFFICIENCY_GATE_KEYS`] for why this one inverts the
/// dynmem default.
#[must_use]
pub fn sufficiency_gate_enabled_from(get: impl Fn(&[&str]) -> Option<String>) -> bool {
    match get(jack_config::DYN_MEM_SUFFICIENCY_GATE_KEYS) {
        Some(v) if !v.trim().is_empty() => !crate::thread::falsy(Some(v.as_str())),
        _ => false,
    }
}

/// Whether the sufficiency gate is enabled, read from the process environment (#549).
#[must_use]
pub fn sufficiency_gate_enabled() -> bool {
    sufficiency_gate_enabled_from(jack_config::env_first_set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::{ThreadState, ThreadUpdate};
    use std::sync::{Arc, Mutex};

    /// #549 §1: the three verdicts from the probability, with the bar as a boundary rather than a
    /// round number. `p == bar` is **sufficient** (`>=`), so a judge pinned exactly at the bar is
    /// not a random failure the day a deployment lands there.
    #[test]
    fn the_verdict_is_sufficient_insufficient_or_unmeasured() {
        assert_eq!(
            sufficiency_verdict(Some(0.9), SUFFICIENCY_BAR),
            SufficiencyVerdictKind::Sufficient
        );
        assert_eq!(
            sufficiency_verdict(Some(SUFFICIENCY_BAR), SUFFICIENCY_BAR),
            SufficiencyVerdictKind::Sufficient,
            "the bar is inclusive — p == bar is sufficient"
        );
        assert_eq!(
            sufficiency_verdict(Some(0.1), SUFFICIENCY_BAR),
            SufficiencyVerdictKind::Insufficient
        );
        assert_eq!(
            sufficiency_verdict(Some(0.0), SUFFICIENCY_BAR),
            SufficiencyVerdictKind::Insufficient,
            "a measured zero is insufficient, never unmeasured"
        );
    }

    /// #549 §1, the load-bearing half: **`None` is not `Sufficient`.** `None` means the check did
    /// not happen — unreachable judge, timeout, or malformed answer — and a check that did not
    /// happen must never be read as consent. This is the assertion that keeps a silent-shed
    /// pipeline from becoming indistinguishable from one with no gate.
    #[test]
    fn a_judge_that_did_not_answer_still_permits_shedding() {
        let kind = sufficiency_verdict(None, SUFFICIENCY_BAR);
        assert_eq!(
            kind,
            SufficiencyVerdictKind::Unmeasured,
            "None is the honest 'not measured', not a fabricated zero"
        );
        // #838 revised this: the verdict no longer decides WHETHER anything is kept, it decides how
        // wide what is kept may be. An unmeasured check must not silently disable folding, or a
        // judge that times out on every fold leaves the session to grow without bound.
        assert!(
            verdict_permits_fold(kind),
            "an unmeasured verdict folds at the session's own limits"
        );
        assert!(
            verdict_permits_fold(SufficiencyVerdictKind::Insufficient),
            "an insufficient verdict folds too — at the widened limits"
        );
        assert!(
            verdict_permits_fold(SufficiencyVerdictKind::Sufficient),
            "sufficient folds at the session's own limits"
        );
    }

    /// #838 — the widen is one **bounded** step, and it stays under the model window.
    ///
    /// The whole point of the change: an insufficient verdict must buy more context without buying
    /// an over-window request. The bounds are asserted as arithmetic, not trusted.
    ///
    /// The trigger does **not** double (see [`widen_limits`]): a trigger raised to 2× switches the
    /// fold off between the two budgets, so the widened limits keep the session's own engage point
    /// and only the tail grows beneath it. The trigger may still move by the **floor** — it is
    /// always at least the widened cap, because a trigger under the cap cannot free anything — so
    /// that case is asserted as the floor, not as "unmoved".
    #[test]
    fn an_insufficient_verdict_widens_by_one_bounded_step() {
        let limits = FoldLimits {
            budget: 10_000,
            tail_count: 8,
            tail_token_cap: 6_000,
        };
        let widened = widen_limits(limits, 200_000, 32_000).expect("room to widen");
        assert_ne!(
            widened.budget,
            limits.budget * WIDEN_FACTOR,
            "the trigger must not double — that is what gated the fold off below it"
        );
        assert_eq!(
            widened.budget,
            widened.tail_token_cap.max(limits.budget),
            "the trigger only ever moves to the widened cap's floor, never to a multiple"
        );
        assert_eq!(
            widened.tail_token_cap,
            limits.tail_token_cap * WIDEN_FACTOR,
            "the verbatim tail is what widens — one step, not unbounded"
        );
        assert_eq!(
            widened.tail_count, limits.tail_count,
            "the count is untouched"
        );
        assert!(
            widened.budget >= widened.tail_token_cap,
            "a trigger below the tail cap could not free anything"
        );
    }

    /// #838 — a narrow window cannot be widened past itself. The output reserve and the quarter held
    /// back for what `request_messages` appends after the fold both apply.
    #[test]
    fn the_widen_never_reaches_the_model_window() {
        let limits = FoldLimits {
            budget: 10_000,
            tail_count: 8,
            tail_token_cap: 6_000,
        };
        // A window so narrow that doubling would overshoot it many times over.
        let window = 20_000;
        let reserve = 5_000u32; // window / 4 — the reserve cap
        let widened = widen_limits(limits, window, reserve).expect("room to widen");
        let usable = window - reserve as usize;
        let ceiling = usable - usable / 4;
        assert!(
            widened.tail_token_cap <= ceiling,
            "the tail is capped at three quarters of what the reserve leaves: {} > {ceiling}",
            widened.tail_token_cap
        );
        assert!(
            widened.budget + reserve as usize <= window,
            "the trigger plus the output reserve must fit inside the window: {} + {reserve} > {window}",
            widened.budget
        );
    }

    /// #838 — already at the ceiling, there is nothing to widen to and the caller keeps its limits.
    #[test]
    fn an_already_wide_fold_reports_nothing_to_widen() {
        let limits = FoldLimits {
            budget: 50_000,
            tail_count: 8,
            tail_token_cap: 40_000,
        };
        assert_eq!(
            widen_limits(limits, 20_000, 5_000),
            None,
            "a budget already past every bound is returned as-is rather than silently narrowed"
        );
    }

    /// #549: the gate is **off by default**, the opposite of the other dynmem switches. Read
    /// through the getter seam so the default is asserted with no environment and no bare
    /// `set_var` (the process environment is global to the test binary).
    #[test]
    fn the_sufficiency_gate_is_off_unless_explicitly_armed() {
        assert!(
            !sufficiency_gate_enabled_from(|_| None),
            "absent means OFF — a flag that can withhold context must win an A/B first"
        );
        assert!(
            !sufficiency_gate_enabled_from(|_| Some(String::new())),
            "an empty value is unset, which is still OFF"
        );
        assert!(
            !sufficiency_gate_enabled_from(|_| Some("0".to_string())),
            "an explicit falsy value is OFF"
        );
        assert!(
            !sufficiency_gate_enabled_from(|_| Some("off".to_string())),
            "an explicit falsy value is OFF"
        );
        assert!(
            sufficiency_gate_enabled_from(|_| Some("1".to_string())),
            "an explicit truthy value arms the gate"
        );
        assert!(
            sufficiency_gate_enabled_from(|_| Some("true".to_string())),
            "an explicit truthy value arms the gate"
        );
        // The inversion is the point: report-back defaults ON and the gate defaults OFF, from the
        // same getter shape.
        assert!(
            reportback_enabled_from(|_| None),
            "contrast: report-back defaults ON, so the two defaults genuinely differ"
        );
    }

    /// #549: `SUFFICIENCY_BAR` is not `JUDGE_BAR` (which lives in jack-core). They agree today; the
    /// assertion is that this crate owns its own number, so a future calibration could move one
    /// without silently moving the other. Documented here so the coincidence is visible.
    #[test]
    fn the_sufficiency_bar_is_its_own_constant() {
        assert_eq!(
            SUFFICIENCY_BAR, 0.7,
            "the shipped value; UNMEASURED, and a future calibration replaces it"
        );
    }

    /// #221 arming regression (`held_session`, !431): the live judge owns a private `Runtime`, and
    /// the `Agent` that holds it is dropped **inside** the session's async runtime at process
    /// teardown. Dropping a `Runtime` from within an async context panics ("Cannot drop a runtime in
    /// a context where blocking is not allowed") unless it is handed off — this asserts the hand-off.
    /// Without the fix this test panics in `drop`.
    #[cfg(feature = "live-transport")]
    #[tokio::test]
    async fn dropping_the_live_judge_inside_a_runtime_does_not_panic() {
        let judge = live_thread_judge(crate::judge::judge_config());
        drop(judge);
    }

    /// A **fake HTTP**: a scripted response per check id, or `None` for an unreachable judge. Records
    /// the ids it was asked, so a test can assert the batched retire call carried one check per pin.
    #[derive(Default)]
    struct Fake {
        verdicts: Mutex<Option<BTreeMap<String, f64>>>,
        asked: Mutex<Vec<String>>,
    }

    impl Fake {
        fn answering(pairs: &[(&str, f64)]) -> Arc<Self> {
            let mut m = BTreeMap::new();
            for (id, p) in pairs {
                m.insert((*id).to_string(), *p);
            }
            Arc::new(Self {
                verdicts: Mutex::new(Some(m)),
                asked: Mutex::new(Vec::new()),
            })
        }

        /// An unreachable judge — every call fails open.
        fn unreachable() -> Arc<Self> {
            Arc::new(Self::default())
        }

        fn judge(self: &Arc<Self>) -> HttpThreadJudge {
            HttpThreadJudge::new(Arc::clone(self))
        }
    }

    impl JudgeTransport for Arc<Fake> {
        fn judge(
            &self,
            _context: &Value,
            checks: &BTreeMap<String, YesNoCheck>,
            _effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            for id in checks.keys() {
                self.asked.lock().unwrap().push(id.clone());
            }
            self.verdicts.lock().unwrap().clone()
        }
    }

    /// #454: the startup smoke is ONE real round-trip. An answering judge is Available and asked
    /// exactly the one known check; a dead judge is Unavailable and its failure is written LOUDLY
    /// to Jack's sink — never a silent success.
    #[test]
    fn the_startup_smoke_reports_availability_and_names_a_failure() {
        let dir = std::env::temp_dir().join(format!("jack-smoke-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sink = dir.join("debug.log");

        let answering = Fake::answering(&[("smoke", 0.97)]);
        assert_eq!(
            startup_smoke(&answering, Some(&sink), 1_000),
            JudgeHealth::Available
        );
        assert_eq!(
            answering.asked.lock().unwrap().clone(),
            vec!["smoke".to_string()],
            "the smoke asks exactly one known yes/no, once"
        );

        let dead = Fake::unreachable();
        match startup_smoke(&dead, Some(&sink), 1_000) {
            JudgeHealth::Unavailable(reason) => assert!(!reason.is_empty()),
            other => panic!("an unreachable judge must be Unavailable, got {other:?}"),
        }
        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert!(
            log.contains("STARTUP SMOKE FAILED") && log.contains("UNAVAILABLE"),
            "the failure is loud and names the judge unavailable: {log}"
        );
        assert!(
            log.contains("startup smoke: judge AVAILABLE"),
            "the success row is legible too: {log}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #454: every call increments `calls`; only a non-null verdict increments `verdicts`. That is
    /// the distinction between "never called" and "called and always erred".
    #[test]
    fn the_judge_counters_separate_calls_from_verdicts() {
        let stats = Arc::new(JudgeStats::new(None));
        let answering = Fake::answering(&[("smoke", 0.9)]);
        let dead = Fake::unreachable();
        // `Arc<Fake>` is itself the `JudgeTransport` impl, so the inner is an Arc of that Arc.
        let checked = CountingTransport {
            inner: Arc::new(answering.clone()),
            stats: Arc::clone(&stats),
        };
        let failed = CountingTransport {
            inner: Arc::new(dead.clone()),
            stats: Arc::clone(&stats),
        };
        let no_checks = BTreeMap::new();

        for _ in 0..2 {
            assert!(checked.judge(&json!({}), &no_checks, None, 100).is_some());
        }
        assert!(failed.judge(&json!({}), &no_checks, None, 100).is_none());

        assert_eq!(stats.counts(), (3, 2), "two answered, one errored");
    }

    /// **#278**: the counting wrapper is the OUTERMOST transport on both arms, so if it lets
    /// `endpoint_class` fall to the trait default every production line says `class=none` and the
    /// real class is masked exactly where an operator reads it. That is the reported defect, so bind
    /// it: the wrapper must report its inner transport's class, reason and unusable flag verbatim.
    #[test]
    fn the_counting_wrapper_delegates_class_reason_and_unusable() {
        struct Library {
            unusable: bool,
        }
        impl JudgeTransport for Library {
            fn judge(
                &self,
                _context: &Value,
                _checks: &BTreeMap<String, YesNoCheck>,
                _effort: Option<Effort>,
                _timeout_ms: u64,
            ) -> Option<BTreeMap<String, f64>> {
                None
            }
            fn endpoint_class(&self) -> EndpointClass {
                EndpointClass::Library
            }
            fn reply_was_unusable(&self) -> bool {
                self.unusable
            }
            fn failure_reason(&self) -> &'static str {
                "desync"
            }
        }
        let stats = Arc::new(JudgeStats::new(None));
        for unusable in [true, false] {
            let counting = CountingTransport {
                inner: Arc::new(Library { unusable }),
                stats: Arc::clone(&stats),
            };
            assert_eq!(
                counting.endpoint_class(),
                EndpointClass::Library,
                "the wrapper must not report the `none` default while wrapping a library judge"
            );
            assert_eq!(counting.failure_reason(), "desync");
            assert_eq!(counting.reply_was_unusable(), unusable);
        }
    }

    /// **#278**: a no-transport judge never reaches out, so it returns `None` in microseconds — the
    /// reported `outcome=unreachable ms=7` shape. It must name itself instead of blaming the network.
    #[test]
    fn the_no_transport_floor_names_itself() {
        assert_eq!(NoTransport.failure_reason(), "no_transport");
        assert_eq!(NoTransport.endpoint_class(), EndpointClass::None);
        assert!(NoTransport
            .judge(&json!({}), &BTreeMap::new(), None, 100)
            .is_none());
    }

    /// #454: the counters are ONE debug line, written at session end (the last handle's drop), with
    #[test]
    fn the_session_counters_line_is_written_once_at_drop() {
        let dir = std::env::temp_dir().join(format!("jack-counters-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let sink = dir.join("debug.log");

        let stats = Arc::new(JudgeStats::new(Some(sink.clone())));
        let answering = Fake::answering(&[("smoke", 0.9)]);
        let counting = CountingTransport {
            inner: Arc::new(answering),
            stats: Arc::clone(&stats),
        };
        assert!(counting
            .judge(&json!({}), &BTreeMap::new(), None, 100)
            .is_some());
        drop(counting);
        drop(stats); // the last handle: emits the one session-end line

        let log = std::fs::read_to_string(&sink).unwrap_or_default();
        assert_eq!(
            log.lines()
                .filter(|line| line.contains("judge counters:"))
                .count(),
            1,
            "exactly one line per session: {log}"
        );
        assert!(
            log.contains("judge counters: calls=1 verdicts=1"),
            "stable field names and the real counts: {log}"
        );

        // A session that never called the judge still reports zero, not silence.
        let zero_sink = dir.join("zero.log");
        let zero = Arc::new(JudgeStats::new(Some(zero_sink.clone())));
        drop(zero);
        let log = std::fs::read_to_string(&zero_sink).unwrap_or_default();
        assert!(
            log.contains("judge counters: calls=0 verdicts=0"),
            "a never-called judge reports zero calls: {log}"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_wording_carries_the_ledger_constraints() {
        // The acknowledgement near-miss must be named in the retire check's no_if (ledger 1a817c45).
        let rc = retire_check("build the table");
        assert!(rc.question.contains("build the table"), "{}", rc.question);
        assert!(
            rc.no_if.contains("acknowledgement"),
            "the acknowledgement near-miss is named: {}",
            rc.no_if
        );
        // The pin and switch questions are distinct — they answer different checks.
        assert_ne!(pin_check().question, switch_check().question);
        // #221 slice 8: the head check is the operator's HEAD_CHECK wording (binary objective vs
        // referent), and it names the referent near-miss in no_if.
        let hc = head_check();
        assert!(
            hc.question.contains("OBJECTIVE/GOAL to pursue"),
            "{}",
            hc.question
        );
        assert!(hc.no_if.contains("referent"), "{}", hc.no_if);
        assert_ne!(hc.question, pin_check().question);
    }

    #[test]
    fn objective_from_verdict_gates_on_the_bar_and_reads_the_switch() {
        // At/above the bar: an objective, with the switch read.
        let o = objective_from_verdict(0.9, 0.9, "  Build the  WIDGET  ").unwrap();
        assert!(o.topic_switch);
        assert_eq!(o.topic, "build the widget", "normalised topic key");
        // Below the bar: not an objective.
        assert!(objective_from_verdict(0.69, 0.9, "hi").is_none());
        // A decisive yes with no switch read: an objective, no switch.
        let o = objective_from_verdict(0.7, 0.0, "hi").unwrap();
        assert!(!o.topic_switch);
    }

    #[test]
    fn a_verdict_pins_a_turn_and_a_retire_verdict_retires_it() {
        let judge = Fake::answering(&[("pin", 0.95), ("switch", 0.02), ("t1", 0.9)]);
        let j = judge.judge();
        let mut st = ThreadState::new(true);
        let up = st.observe_turn("t1", "build the table", &j);
        assert!(matches!(up, ThreadUpdate::Pinned { .. }), "{up:?}");
        assert_eq!(st.pins().len(), 1);
        // A later objective that resolves t1: the batched retire check retires it.
        let up = st.observe_turn("t2", "the table is done, now write the report", &j);
        assert!(
            up.retired().iter().any(|p| p.id == "t1"),
            "t1 retired: {:?}",
            up.retired()
        );
        // The retire request asked one check per existing pin.
        assert!(judge.asked.lock().unwrap().iter().any(|id| id == "t1"));
    }

    #[test]
    fn unreachable_judge_is_fail_open_and_leaves_state_unchanged() {
        let judge = Fake::unreachable();
        let j = judge.judge();
        let mut st = ThreadState::new(true);
        let up = st.observe_turn("t1", "build the table", &j);
        assert_eq!(up, ThreadUpdate::Noop, "fail-open: no pin, no error");
        assert!(
            st.pins().is_empty(),
            "state unchanged on an unreachable judge"
        );
    }

    #[test]
    fn a_below_bar_pin_verdict_does_not_pin() {
        // The judge answered, but not an objective (below the bar) — no pin, no error.
        let judge = Fake::answering(&[("pin", 0.1), ("switch", 0.0)]);
        let mut st = ThreadState::new(true);
        assert_eq!(
            st.observe_turn("t1", "thanks!", &judge.judge()),
            ThreadUpdate::Noop
        );
        assert!(st.pins().is_empty());
    }

    #[test]
    fn supersedes_with_no_pins_makes_no_request() {
        let judge = Fake::answering(&[("pin", 0.9)]);
        let mut st = ThreadState::new(true);
        // No pins yet: check 2 must short-circuit without touching the transport.
        st.observe_turn("t1", "hi", &judge.judge());
        let asked = judge.asked.lock().unwrap().clone();
        // Only the check-1 ids were asked; there was no retire check to send.
        assert!(
            !asked.iter().any(|id| id.starts_with('t')),
            "no per-pin retire check was sent: {asked:?}"
        );
    }

    /// #224: selecting the library mode on a build with no provisioned judge child must be
    /// **fail-open** — the transport is absent, the tier is a quiet no-op, the turn is never an
    /// error. The provision is supplied explicitly so process env (`JACK_JUDGE_CHILD`) cannot make
    /// this assertion depend on the machine. (The library child itself is not provisioned by a
    /// network side-door.)
    #[cfg(feature = "live-transport")]
    #[test]
    fn library_mode_without_a_provisioned_child_is_fail_open() {
        let cfg = JudgeConfig {
            url: "http://unused".into(),
            model: None,
            api_key: None,
            mode: crate::judge::JudgeMode::Library,
            mode_explicit: true,
            configured: true,
            main_route: false,
        };
        let j = live_thread_judge_with(cfg, crate::judge_child::JudgeProvision::default());
        let mut st = ThreadState::new(true);
        assert_eq!(
            st.observe_turn("t1", "build the table", &j),
            ThreadUpdate::Noop,
            "absent library transport is fail-open"
        );
        assert!(st.pins().is_empty());
    }

    /// #272: an install that ships `bin/jack-hunch` + `etc/jack/judge-managed.json` must use them
    /// without the user exporting a knob; an explicit mode always wins; no installed child leaves
    /// the fail-safe HTTP default.
    #[cfg(feature = "live-transport")]
    #[test]
    fn an_installed_child_selects_library_unless_the_mode_was_named() {
        let dir = std::env::temp_dir().join(format!("jack-effective-mode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let child = dir.join("jack-hunch");
        let managed = dir.join("judge-managed.json");
        std::fs::write(&child, "#!/bin/sh\n").unwrap();
        std::fs::write(&managed, "{}\n").unwrap();
        let installed = crate::judge_child::JudgeProvision {
            child: Some(child),
            managed_config: Some(managed),
            manifest: None,
        };
        let cfg = |mode, mode_explicit| JudgeConfig {
            url: String::new(),
            model: None,
            api_key: None,
            mode,
            mode_explicit,
            // #679: this row only asserts the mode dispatch, but the flag must be honest: an
            // exported mode is the one selector it names.
            configured: mode_explicit,
            main_route: false,
        };
        assert_eq!(
            effective_mode(&cfg(crate::judge::JudgeMode::Http, false), &installed),
            crate::judge::JudgeMode::Library,
            "an installed child is used without an exported knob"
        );
        assert_eq!(
            effective_mode(&cfg(crate::judge::JudgeMode::Http, true), &installed),
            crate::judge::JudgeMode::Http,
            "an explicit mode wins, including an explicit http"
        );
        assert_eq!(
            effective_mode(
                &cfg(crate::judge::JudgeMode::Library, false),
                &crate::judge_child::JudgeProvision::default()
            ),
            crate::judge::JudgeMode::Http,
            "no installed child leaves the fail-safe HTTP default"
        );
    }

    /// #731 (B), **as reverted**: the session model fills an unset judge override, and an explicit
    /// `JACK_JUDGE_MODEL` always wins.
    ///
    /// This pins the #272 behaviour at the [`SessionJudge::resolve`] seam — the shape the session
    /// actually uses — because #731 (B) proposed stopping that fallback (`with_session_model(None)`)
    /// and blocking CI arm 6 caught it: a managed file with **no** model leaves the child yielding
    /// no constrained call at all, so the shipped default judge silently stops judging. The
    /// `bundle-session-smoke` arm asserts this on the installed artifact; this row is the same fact
    /// one layer in, so the next proposal to blank the file fails here first.
    ///
    /// It goes through `resolve` rather than `LibraryTransport` directly for that reason: an earlier
    /// #731 row exercised the transport and stayed green while the shipped path was broken.
    #[cfg(all(unix, feature = "live-transport"))]
    #[test]
    fn an_unset_judge_override_takes_the_session_model_and_the_override_still_wins() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("jack-judge-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let child = dir.join("jack-hunch");
        let managed = dir.join("judge-managed.json");
        // Answers every line with non-JSON, so the startup smoke finishes at once and fails open.
        // What this test reads is the file the SPAWN writes, not a verdict.
        std::fs::write(
            &child,
            "#!/bin/sh\nwhile IFS= read -r line; do /bin/echo 'not-json'; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o755)).unwrap();

        let provision = || crate::judge_child::JudgeProvision {
            child: Some(child.clone()),
            managed_config: Some(managed.clone()),
            manifest: None,
        };
        let resolved_model = |judge_model: Option<&str>| {
            std::fs::write(&managed, "{}\n").unwrap();
            let _judge = SessionJudge::resolve(
                JudgeConfig {
                    url: String::new(),
                    model: judge_model.map(str::to_string),
                    api_key: None,
                    mode: crate::judge::JudgeMode::Library,
                    mode_explicit: true,
                    configured: true,
                    main_route: false,
                },
                provision(),
                // The session's own model — the value #731 (B) proposed dropping.
                Some("session-main"),
                None,
            );
            let text = std::fs::read_to_string(&managed).unwrap();
            let body: Value = serde_json::from_str(&text).unwrap();
            body.get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        };

        assert_eq!(
            resolved_model(None).as_deref(),
            Some("session-main"),
            "#272: with no JACK_JUDGE_MODEL the managed config names the session's model. A file \
             with no model makes the child yield no constrained call at all, which is why #731 (B) \
             was reverted"
        );
        assert_eq!(
            resolved_model(Some("judge-own-model")).as_deref(),
            Some("judge-own-model"),
            "an explicit JACK_JUDGE_MODEL is never replaced by the session's model"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #681: an unwritable managed config is named at STARTUP, not left to a lazy spawn failure.
    ///
    /// The managed config is rewritten on every spawn, so a readable-but-unwritable file means the
    /// child never starts — and because the judge is fail-open the session simply goes silent. The
    /// session's resolution must instead report UNAVAILABLE with the file and the cause, and must
    /// do so WITHOUT spending a startup smoke's round-trip reaching a less specific reason.
    #[cfg(all(unix, feature = "live-transport"))]
    #[test]
    fn an_unwritable_managed_config_is_named_at_startup() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("jack-unwritable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let child = dir.join("jack-hunch");
        let managed = dir.join("judge-managed.json");
        // A child that never answers: if the smoke ran, this is what would burn the whole 20 s.
        std::fs::write(&child, "#!/bin/sh\nexec sleep 60\n").unwrap();
        std::fs::write(&managed, "{}\n").unwrap();
        std::fs::set_permissions(&managed, std::fs::Permissions::from_mode(0o444)).unwrap();

        // CI's `test` job runs as root, where a mode bit denies nothing (`orchestrate.rs` names the
        // same caveat). Detect that rather than asserting a property this UID cannot violate.
        let probe_denied = std::fs::OpenOptions::new()
            .write(true)
            .open(&managed)
            .is_err();
        if !probe_denied {
            eprintln!(
                "this process can write a 0444 file (root); the startup naming cannot be shown"
            );
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }

        let provision = crate::judge_child::JudgeProvision {
            child: Some(child),
            managed_config: Some(managed.clone()),
            manifest: None,
        };
        let judge = SessionJudge::resolve(
            JudgeConfig {
                url: String::new(),
                model: None,
                api_key: None,
                mode: crate::judge::JudgeMode::Library,
                mode_explicit: true,
                configured: true,
                main_route: false,
            },
            provision,
            None,
            None,
        );
        let reason = judge
            .unavailable_reason()
            .expect("an unwritable managed config must be Unavailable at startup");
        assert!(
            reason.contains(&managed.display().to_string()),
            "the startup reason names the FILE: {reason}"
        );
        assert!(
            reason.contains("not writable") && reason.contains("JACK_JUDGE_MANAGED_CONFIG"),
            "the startup reason names the cause and the fix: {reason}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
