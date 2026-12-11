//! The **production** [`OutputObserver`] for #696: Hunch decides what a look at a long `Bash` call
//! means.
//!
//! # Why this lives here and not in `jack-tools`
//!
//! `jack-tools` owns the observation machinery (the bounded tail, the cheap signals, the
//! backing-off schedule), but it must not learn about the judge: a `jack-tools -> jack-dynmem` edge
//! would invert the crate graph, since the judge already reaches into the tool surface for its
//! prompt. So `jack-tools` defines the [`OutputObserver`] trait and takes one at session start;
//! this crate — the only one that can reach Hunch — supplies the real implementation and wires it.
//!
//! # What it does, and what it deliberately does not
//!
//! The operator's ruling is *observe, do not pattern-match*: no silence timer and no grep decides
//! anything here. Code hands Hunch the tail it actually saw plus the cheap signals, and Hunch picks
//! one of `continue` / `abort` / `steer`. **This module never inspects the output for a keyword.**
//!
//! Both questions ride ONE `/v1/judge` call: checks over a shared context run in parallel on a
//! cached prefix, so asking two costs barely more than asking one, and a look is already a rare
//! event on the schedule.
//!
//! # Fail-safe, which is the whole contract
//!
//! Every path that is not a confident verdict is [`Action::Continue`]: no transport, unreachable,
//! timed out, unparseable, a probability in the shrug band. A judge outage may never kill the
//! operator's build — the wall-clock timeout stays the hard ceiling.
//!
//! The model is whatever the session's Hunch is configured with. Nothing here names a model:
//! `judge_config().model` is already `None` on the session transport, so the service applies its
//! own configured default, which is the #562 rule.

use std::collections::BTreeMap;
use std::sync::Arc;

use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_tools::observe::{Action, ObserveRequest, OutputObserver};

/// The transport's own budget for one look.
///
/// A look sits in `Bash`'s wait loop on a backing-off schedule, so its latency delays the decision
/// point, not the command — but it still must be bounded well inside the shortest interval
/// (`FIRST_LOOK`, 30 s), or a slow judge would make looks queue up behind each other. A timeout is
/// fail-open (`Continue`), so the bound is safe to be tight.
pub const LOOK_TIMEOUT_MS: u64 = 8_000;

/// How long this module waits for the transport before giving up and continuing.
///
/// Slightly above [`LOOK_TIMEOUT_MS`] so the transport's own timeout normally fires first and the
/// caller gets the real reason; this is the belt for a transport that ignores its budget.
const JOIN_TIMEOUT_MS: u64 = LOOK_TIMEOUT_MS + 2_000;

/// The likelihood at which a look acts.
///
/// The same `UNSURE_HIGH` band the rest of the judge uses: below it a read is a shrug, and a shrug
/// must not kill a build. Acting on a coin flip is the one outcome worse than waiting.
pub const ACT_AT: f64 = jack_dynmem::UNSURE_HIGH;

/// What a steer tells the model, before the evidence line is appended.
///
/// Phrased for the model's correction — "waiting longer is the mistake" — rather than describing
/// the judge. [`ObserveRequest::steer_note`] appends the last real output line, so the note carries
/// the evidence the judgement was made on.
const STEER_REASON: &str =
    "the output already shows the thing this command was waiting for, so waiting longer is the \
     mistake — use what is already there";

/// The session's [`OutputObserver`]: one look, one Hunch call, one action.
pub struct HunchObserver {
    /// The session's shared transport — the SAME one the deferred selector, the stop gate and the
    /// reply-language guard use, so a session runs one Hunch child rather than one per feature.
    transport: Arc<dyn JudgeTransport>,
}

impl HunchObserver {
    /// An observer over the session's judge.
    #[must_use]
    pub fn new(transport: Arc<dyn JudgeTransport>) -> Self {
        Self { transport }
    }

    /// The two questions a look asks, over the observation's own context.
    ///
    /// Both are `YesNoCheck`s with an explicit `yes_if` and `no_if`, because the near-miss is where
    /// a judge errs: a build that is quiet between two lines resembles a hang, and the `no_if`
    /// names that resemblance so the answer is not a keyword match on "stuck".
    fn checks() -> BTreeMap<String, YesNoCheck> {
        let mut checks = BTreeMap::new();
        checks.insert(
            "abort".to_string(),
            YesNoCheck::new(
                "Should Jack stop this shell command now instead of waiting for it?",
                "The command cannot finish, or is waiting for something that will never happen: \
                 an unbounded loop, a wait for a condition that is never met, a prompt nobody can \
                 answer. Stopping it loses nothing that was going to arrive.",
                "The command is still doing work that will finish: compiling, downloading, tests \
                 running, a server that is still starting. It is making progress, or is quiet \
                 between two steps in the ordinary way. Waiting is correct.",
            ),
        );
        checks.insert(
            "steer".to_string(),
            YesNoCheck::new(
                "Has the thing this command was waiting for ALREADY happened, so the model should \
                 be told rather than left waiting?",
                "The output already shows the awaited event: a server printing that it is \
                 listening, a build printing that it finished, a condition that has plainly been \
                 met. Waiting longer only burns time.",
                "The awaited event has not happened yet, or the output shows nothing that answers \
                 what the command was for. There is nothing to tell the model that it does not \
                 already see.",
            ),
        );
        checks
    }

    /// The context both checks are asked about — the observation, in the judge's own terms.
    fn context(request: &ObserveRequest) -> serde_json::Value {
        serde_json::json!({
            "task": {
                "command": request.command,
                "explanation": "The model asked Jack to run this shell command in the workspace.",
            },
            "observed": {
                "look_number": request.observation.look,
                "elapsed_seconds": request.observation.elapsed.as_secs_f64().round(),
                "bytes_since_last_look": request.observation.bytes_since_last_look,
                "seconds_since_new_line": request
                    .observation
                    .since_new_line
                    .as_secs_f64()
                    .round(),
                "output_keeps_repeating": request.observation.repeating,
                "output_tail": request.observation.tail,
            },
        })
    }
}

impl OutputObserver for HunchObserver {
    fn look(&self, request: &ObserveRequest) -> Action {
        let context = Self::context(request);
        let checks = Self::checks();
        // The live transport `block_on`s its own runtime, and this runs inside `Bash`'s wait loop,
        // which is itself reached from the session's async turn path — calling it on THIS thread
        // panics with "Cannot start a runtime from within a runtime" (the trap already recorded on
        // the deferred gate). So hand the call to a plain OS thread and wait for it with our own
        // bound; a thread that overruns is simply abandoned, which returns `Continue` like any
        // other failure.
        let transport = Arc::clone(&self.transport);
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("jack-bash-observe".to_string())
            .spawn(move || {
                let verdicts =
                    transport.judge(&context, &checks, Some(Effort::Low), LOOK_TIMEOUT_MS);
                let _ = tx.send(verdicts);
            });
        if spawned.is_err() {
            // No thread to ask on — unreachable in practice, and `Continue` like any other failure.
            return Action::Continue;
        }
        let Ok(verdicts) = rx.recv_timeout(std::time::Duration::from_millis(JOIN_TIMEOUT_MS))
        else {
            // Timed out or the thread died without sending: the judge did not answer.
            return Action::Continue;
        };
        // `None` is the documented fail-open (unreachable, non-2xx, timeout, unreadable shape).
        let Some(verdicts) = verdicts else {
            return Action::Continue;
        };
        // Abort first: it is the destructive action, so it needs the stronger claim. A look that is
        // unsure about aborting but confident about steering steers, which is strictly safer — the
        // model gets the evidence and decides, rather than the call being killed outright.
        if verdicts.get("abort").is_some_and(|p| *p > ACT_AT) {
            return Action::Abort;
        }
        if verdicts.get("steer").is_some_and(|p| *p > ACT_AT) {
            return Action::Steer(STEER_REASON.to_string());
        }
        Action::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_tools::observe::Observation;
    use std::sync::Mutex;

    /// A transport that answers a fixed map, recording what it was asked.
    struct Scripted {
        answer: Mutex<Option<BTreeMap<String, f64>>>,
        asked: Mutex<Vec<(serde_json::Value, BTreeMap<String, YesNoCheck>)>>,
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
            context: &serde_json::Value,
            checks: &BTreeMap<String, YesNoCheck>,
            _effort: Option<Effort>,
            _timeout_ms: u64,
        ) -> Option<BTreeMap<String, f64>> {
            self.asked
                .lock()
                .unwrap()
                .push((context.clone(), checks.clone()));
            self.answer.lock().unwrap().clone()
        }
    }

    fn request(tail: &str) -> ObserveRequest {
        ObserveRequest {
            command: "./serve.sh".to_string(),
            observation: Observation {
                look: 1,
                elapsed: std::time::Duration::from_secs(45),
                tail: tail.to_string(),
                bytes_since_last_look: 27,
                since_new_line: std::time::Duration::from_secs(30),
                repeating: false,
            },
        }
    }

    fn verdicts(abort: f64, steer: f64) -> Option<BTreeMap<String, f64>> {
        let mut map = BTreeMap::new();
        map.insert("abort".to_string(), abort);
        map.insert("steer".to_string(), steer);
        Some(map)
    }

    /// A judge that cannot be reached is `Continue`, never an abort. This is the property that lets
    /// the switch be turned on at all: a Hunch outage may not kill the operator's build.
    #[test]
    fn an_unreachable_judge_means_continue() {
        let observer = HunchObserver::new(Scripted::new(None));
        assert_eq!(observer.look(&request("building\n")), Action::Continue);
    }

    /// A confident abort is carried through as an abort.
    #[test]
    fn a_confident_abort_is_an_abort() {
        let observer = HunchObserver::new(Scripted::new(verdicts(0.97, 0.02)));
        assert_eq!(observer.look(&request("waiting\nwaiting\n")), Action::Abort);
    }

    /// A confident steer carries the evidence: the note names what was seen, so the model can act.
    #[test]
    fn a_confident_steer_carries_the_evidence_line() {
        let observer = HunchObserver::new(Scripted::new(verdicts(0.05, 0.96)));
        match observer.look(&request("booting\nserver ready on :8081\n")) {
            Action::Steer(why) => {
                let note = request("booting\nserver ready on :8081\n").steer_note(&why);
                assert!(
                    note.contains("server ready on :8081"),
                    "the evidence was dropped: {note}"
                );
            }
            other => panic!("a confident steer was not carried: {other:?}"),
        }
    }

    /// A shrug in the middle band is `Continue`: acting on a coin flip is worse than waiting.
    #[test]
    fn a_shrug_means_continue() {
        let observer = HunchObserver::new(Scripted::new(verdicts(0.5, 0.5)));
        assert_eq!(observer.look(&request("building\n")), Action::Continue);
    }

    /// Abort outranks steer: if the judge is confident about both, the command is stopped (the
    /// steer branch would otherwise hand the model a note about a call that is still running).
    #[test]
    fn abort_outranks_steer() {
        let observer = HunchObserver::new(Scripted::new(verdicts(0.99, 0.99)));
        assert_eq!(observer.look(&request("waiting\n")), Action::Abort);
    }

    /// One look is ONE judge call carrying both questions — the cost rule this feature is held to.
    #[test]
    fn one_look_asks_one_judge_call_with_both_checks() {
        let transport = Scripted::new(verdicts(0.02, 0.02));
        let observer = HunchObserver::new(Arc::clone(&transport) as Arc<dyn JudgeTransport>);
        let _ = observer.look(&request("building\n"));
        let asked = transport.asked.lock().unwrap();
        assert_eq!(asked.len(), 1, "a look made {} judge calls", asked.len());
        let checks = &asked[0].1;
        assert!(
            checks.contains_key("abort"),
            "the abort check was not asked"
        );
        assert!(
            checks.contains_key("steer"),
            "the steer check was not asked"
        );
        // The observation reaches the judge: the tail and the signals it decides from.
        let context = asked[0].0.to_string();
        assert!(
            context.contains("building"),
            "the tail was not sent: {context}"
        );
        assert!(
            context.contains("seconds_since_new_line"),
            "the silence signal was not sent: {context}"
        );
    }
}
