//! The **production** [`WatchJudge`] for #764: Hunch decides what a window of watched output means.
//!
//! # Why this lives here and not in `jack-tools`
//!
//! Exactly the split `observe_hunch` documents for the same reason: `jack-tools` owns the watching
//! machinery (the byte offsets, the cheap tiers, the supervisor, the wake) but must not learn about
//! the judge, because a `jack-tools -> jack-dynmem` edge would invert the crate graph — the judge
//! already reaches into the tool surface for its prompt. `jack-tools` defines the [`WatchJudge`]
//! trait and takes one at arm time; this crate, the only one that can reach Hunch, supplies the real
//! implementation and wires it through [`jack_tools::JudgeSlot`].
//!
//! # What it does, and what it deliberately does not
//!
//! The operator's ruling is *watch the output and act on certain outputs, using Hunch to decide
//! whether it needs to act*: no regex is parsed here and no keyword is matched. Code hands Hunch the
//! goal **in the model's own words**, the newest output, and the cheap orientation around it
//! (silence, a rotation, a skip), and Hunch answers which of the news verdicts — or plain progress —
//! this window is. The four cheap tiers (a watched command's exit, a fatal signature, silence past
//! the stall window, a spent budget) run in `jack-tools` **before** this is ever asked.
//!
//! # Three questions, and why they are three
//!
//! The verdict is one of `done-success | done-failure | needs-attention | progress`, so the judge is
//! asked three binaries over ONE shared context — checks on a cached prefix cost barely more than one
//! — and the caller takes the most consequential confident answer. **`failed` is asked before `done`
//! and `done` before `attention`**: a run that fails on its last line is a failure even though it
//! also, in a sense, ended, and a real problem outranks a general "something is here".
//!
//! # The two verdicts this cannot reach, and why
//!
//! `stalled` (nothing arrived for the window) and `stopped` (a human asked) are decided by code in
//! the supervisor — there is nothing to judge when no bytes arrived. `ignore` is reachable: it is
//! what an empty or wholly unmemorable window gets, and it keeps the status line honest instead of
//! reporting the previous look as current.
//!
//! # Fail-open, which is the whole contract
//!
//! Every path that is not a confident verdict is [`Verdict::Progress`]: no transport, unreachable,
//! timed out, unparseable, or a probability in the shrug band. A judge outage may never end a watch —
//! output is only lost by a *terminal* verdict, and `progress` is not terminal, so a Hunch outage
//! costs looks, never evidence. `ignore` would be the true "no opinion", but it makes the status row
//! read "nothing new" about a chunk that plainly arrived, so `progress` is the safer default here.
//!
//! The model is whatever the session's judge is configured with; nothing here names a model.

use std::collections::BTreeMap;
use std::sync::Arc;

use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_tools::watch_output::{Judged, LookRequest, Verdict, WatchJudge};

/// The transport's own budget for one look.
///
/// Well inside the shortest look interval (30 s), so a slow judge can never make looks queue behind
/// each other. A timeout fails open, so a tight bound is safe.
const LOOK_TIMEOUT_MS: u64 = 8_000;

/// How long the supervisor waits before it treats a silent judge as "no opinion".
///
/// Slightly above [`LOOK_TIMEOUT_MS`] so the transport's own timer normally fires first and the look
/// records the real reason; this is the belt for a transport that ignores its own budget.
const JOIN_TIMEOUT_MS: u64 = LOOK_TIMEOUT_MS + 2_000;

/// The likelihood at which a check is believed.
///
/// The `UNSURE_HIGH` band every other judged site uses. Under it a read is a shrug, and a shrug must
/// not end a watch.
const ACT_AT: f64 = jack_dynmem::UNSURE_HIGH;

/// The session's [`WatchJudge`]: one window, three Hunch checks, one verdict.
pub struct HunchWatchJudge {
    /// The session's shared transport — the same one the deferred selector, the stop gate and the
    /// language guard use, so a session runs one Hunch child rather than one per feature.
    transport: Arc<dyn JudgeTransport>,
}

impl std::fmt::Debug for HunchWatchJudge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HunchWatchJudge").finish_non_exhaustive()
    }
}

impl HunchWatchJudge {
    /// A judge over the session's transport.
    #[must_use]
    pub fn new(transport: Arc<dyn JudgeTransport>) -> Self {
        Self { transport }
    }

    /// The three questions a look asks.
    ///
    /// Every one carries an explicit `no_if` naming the near-miss, because that is where a judge
    /// errs: ordinary progress resembles both a finish (the step it was on is over) and a failure
    /// (it went quiet, or printed a line with "error" in it), and each `no_if` declares the
    /// resemblance so the answer is not a keyword match.
    fn checks() -> BTreeMap<String, YesNoCheck> {
        let mut checks = BTreeMap::new();
        checks.insert(
            "failed".to_string(),
            YesNoCheck::new(
                "Has the watched work FAILED, so that nothing more will arrive from it?",
                "It ended badly or is stuck on a real error: a traceback or panic, a build that \
                 broke, an OOM or a kill, a permission or port or disk error, a prompt nobody can \
                 answer, a run that plainly will not finish.",
                "It is still doing its ordinary work, or the trouble is minor and already worked \
                 around: a retry that then succeeded, a deprecation warning, a single transient \
                 timeout the script handles. Do not call a run failed only because a line says \
                 'error'.",
            ),
        );
        checks.insert(
            "done".to_string(),
            YesNoCheck::new(
                "Has the thing the goal describes been REACHED, so there is nothing left to wait \
                 for?",
                "The output shows the finished result the goal named: the build linked, the deploy \
                 went live, the fetch reported its total, the server printed that it is listening. \
                 The goal the model stated has been satisfied.",
                "Only a step TOWARDS it has completed — a stage, a dependency, a download inside a \
                 longer build, a first request served. The run continues and the goal is still \
                 ahead, so ending the watch now would lose it.",
            ),
        );
        checks.insert(
            "attention".to_string(),
            YesNoCheck::new(
                "Is there something in this output the model must be told about NOW, even though \
                 the run carries on?",
                "Something needs a decision or is worth acting on: an unexpected shape, an\n \
                 interactive prompt, a warning that changes the plan, a milestone the model \
                 explicitly said it was waiting to see, a partial failure that still leaves it \
                 running.",
                "It is only the usual chatter — progress bars, per-item lines, the same heartbeat — \
                 with nothing that would change what the model does next. Order of business: \
                 telling the model every line is the same as telling it nothing.",
            ),
        );
        checks
    }

    /// The context all three checks are asked about: the goal in the model's words, the output, and
    /// the cheap orientation code already measured.
    fn context(request: &LookRequest) -> serde_json::Value {
        serde_json::json!({
            "watching": {
                "what": request.what,
                "goal_in_the_models_own_words": request.goal,
            },
            "observed": {
                "seconds_since_any_new_output": request.since_new_output.as_secs_f64().round(),
                "log_restarted": request.restarted,
                "window_skipped_ahead": request.skipped,
                "new_output": request.text,
            },
            // Shown, never applied: a hint is a line the model expected, and its presence is
            // orientation for the answer, not a trigger.
            "lines_the_model_expected_to_see_somewhere": request.hints,
            "those_present_in_this_window": request.matches,
        })
    }
}

impl WatchJudge for HunchWatchJudge {
    fn judge(&self, request: &LookRequest) -> Option<Judged> {
        let context = Self::context(request);
        let checks = Self::checks();
        // The live transport `block_on`s its own runtime, so run it on a plain OS thread and wait
        // with our own bound. A judge that cannot be reached is PROGRESS, never a silent `None`:
        // `None` reads as "no opinion" and the watch must survive an outage either way.
        let transport = Arc::clone(&self.transport);
        let (tx, rx) = std::sync::mpsc::channel();
        if std::thread::Builder::new()
            .name("jack-watch-hunch".to_string())
            .spawn(move || {
                let verdicts =
                    transport.judge(&context, &checks, Some(Effort::Low), LOOK_TIMEOUT_MS);
                let _ = tx.send(verdicts);
            })
            .is_err()
        {
            return Some(Judged::new(
                Verdict::Progress,
                "the judge thread could not be started, so this window is left for the next look"
                    .to_string(),
            ));
        }
        let verdicts = rx
            .recv_timeout(std::time::Duration::from_millis(JOIN_TIMEOUT_MS))
            .ok()
            .flatten();
        let Some(verdicts) = verdicts else {
            return Some(Judged::new(
                Verdict::Progress,
                "the judge could not be reached, so this window is left for the next look"
                    .to_string(),
            ));
        };
        Self::decide(&verdicts)
    }
}

impl HunchWatchJudge {
    /// Turn three probabilities into one verdict, most consequential first.
    ///
    /// `None` means "no opinion" and is returned as [`Verdict::Progress`], never as a terminal one:
    /// the supervisor treats `None` as progress too, so a silent judge and an unsure one agree.
    fn decide(verdicts: &BTreeMap<String, f64>) -> Option<Judged> {
        let said = |key: &str| verdicts.get(key).copied().unwrap_or(0.0);
        let failed = said("failed");
        let done = said("done");
        let attention = said("attention");
        if failed > ACT_AT {
            return Some(Judged::new(
                Verdict::DoneFailure,
                format!("the judge read this as a failure ({failed:.2})"),
            ));
        }
        if done > ACT_AT {
            return Some(Judged::new(
                Verdict::DoneSuccess,
                format!("the judge reads the goal as reached ({done:.2})"),
            ));
        }
        // An explicit `attention` that outranks everything else is news; otherwise the window is
        // leave the status alone and look again.
        if attention > ACT_AT {
            return Some(Judged::new(
                Verdict::NeedsAttention,
                format!("the judge flagged this for attention ({attention:.2})"),
            ));
        }
        Some(Judged::new(Verdict::Progress, String::new()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// A transport answering a fixed map, recording what it was asked.
    struct Scripted {
        answer: Mutex<Option<BTreeMap<String, f64>>>,
        asked: Mutex<Vec<BTreeMap<String, YesNoCheck>>>,
    }

    impl Scripted {
        fn new(answer: Option<BTreeMap<String, f64>>) -> Arc<Self> {
            Arc::new(Self {
                answer: Mutex::new(answer),
                asked: Mutex::new(Vec::new()),
            })
        }
    }

    impl JudgeTransport for Scripted {
        fn judge(
            &self,
            _context: &serde_json::Value,
            checks: &BTreeMap<String, YesNoCheck>,
            _effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            self.asked.lock().unwrap().push(checks.clone());
            self.answer.lock().unwrap().clone()
        }
    }

    fn request(text: &str) -> LookRequest {
        LookRequest {
            what: "the output of background job `job-1`".to_string(),
            goal: "the fetch run finishes or fails".to_string(),
            hints: vec!["START".to_string()],
            matches: Vec::new(),
            text: text.to_string(),
            since_new_output: std::time::Duration::from_secs(1),
            restarted: false,
            skipped: false,
        }
    }

    fn answer(failed: f64, done: f64, attention: f64) -> Option<BTreeMap<String, f64>> {
        let mut map = BTreeMap::new();
        map.insert("failed".to_string(), failed);
        map.insert("done".to_string(), done);
        map.insert("attention".to_string(), attention);
        Some(map)
    }

    /// An unreachable judge is progress, never a terminal verdict: the watch must survive an outage.
    #[test]
    fn an_unreachable_judge_is_progress() {
        let judge = HunchWatchJudge::new(Scripted::new(None));
        assert_eq!(
            judge.judge(&request("working\n")).map(|j| j.verdict),
            Some(Verdict::Progress)
        );
    }

    /// Every question below the bar is progress, and progress is not a wake.
    #[test]
    fn a_shrug_is_progress() {
        let judge = HunchWatchJudge::new(Scripted::new(answer(0.2, 0.3, 0.4)));
        assert_eq!(
            judge.judge(&request("line\n")).map(|j| j.verdict),
            Some(Verdict::Progress)
        );
    }

    /// A confident failure wins even when the same window also looks finished, and carries a reason.
    #[test]
    fn a_failure_outranks_a_finish() {
        let judge = HunchWatchJudge::new(Scripted::new(answer(0.97, 0.93, 0.9)));
        let judged = judge.judge(&request("boom\n")).expect("a verdict");
        assert_eq!(judged.verdict, Verdict::DoneFailure);
        assert!(judged.reason.contains("failure"), "{:?}", judged.reason);
    }

    /// A finish outranks attention: a reached goal is more specific than "something is here".
    #[test]
    fn a_finish_outranks_attention() {
        let judge = HunchWatchJudge::new(Scripted::new(answer(0.1, 0.95, 0.92)));
        assert_eq!(
            judge.judge(&request("done\n")).map(|j| j.verdict),
            Some(Verdict::DoneSuccess)
        );
    }

    /// Attention on its own is the news verdict it claims to be.
    #[test]
    fn attention_alone_is_attention() {
        let judge = HunchWatchJudge::new(Scripted::new(answer(0.2, 0.3, 0.96)));
        assert_eq!(
            judge.judge(&request("Traceback?\n")).map(|j| j.verdict),
            Some(Verdict::NeedsAttention)
        );
    }

    /// All three questions go out on ONE call, and the goal is carried verbatim.
    #[test]
    fn the_three_questions_are_asked_together_with_the_goal() {
        let scripted = Scripted::new(answer(0.1, 0.1, 0.1));
        let judge = HunchWatchJudge::new(Arc::clone(&scripted) as Arc<dyn JudgeTransport>);
        let _ = judge.judge(&request("x\n"));
        let asked = scripted.asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "one call, not three");
        assert_eq!(asked[0].len(), 3);
        for key in ["failed", "done", "attention"] {
            assert!(asked[0].contains_key(key), "missing {key}");
        }
    }
}
