//! Why the agent loop stopped, and the stop-gates that decide it.
//!
//! Stop conditions are the core's own concern (plan §5): the loop checks them between
//! turns rather than asking the model again. The two named gates below are the §3
//! landmines made explicit:
//!
//! - a **streamed tool call that never arrived** (the vLLM `no_stream_toolcalls` shape),
//! - **narrate-and-stop** — the model describes a tool action and ends the turn without
//!   emitting the call. It is caught *here*, as a stop-gate, not by spending a second
//!   model call to recover it.

/// Why the agent loop stopped after a turn.
///
/// A non-`EndTurn` outcome is a **failure the user must be able to name**. `#290`: the interactive
/// runner collapsed every failure into the renderer's payload-free "failed" footer, so a turn that
/// stopped after a successful tool call read exactly like a provider crash. [`Self::failure_detail`]
/// is the one-line, plain-English cause carried to the UI (and the transcript); it never returns a
/// wire spelling (`end_turn`, `streamed_tool_call_lost`, …) — the #145 rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    /// The assistant finished its answer without requesting a tool.
    EndTurn,
    /// The configured maximum turn count was reached.
    MaxTurns,
    /// A stop-gate fired: the turn carried a signal the loop must not paper over, named
    /// by the [`StopCondition`].
    StopCondition(StopCondition),
    /// The turn was aborted (user interrupt or cancellation).
    Aborted,
    /// §10.2 (#303 S3): the turn-end verification gate blocked the turn, the model was given one
    /// self-correction turn, and the gate blocked it again — honored as prevent-continuation so a
    /// stubborn model cannot loop. The turn is **not** verified: staged facts are dropped.
    StopGatePrevented,
    /// #390: a **verification** child spent its whole tool budget. The run is hard-stopped rather
    /// than allowed to keep running checks or to end on a text reply that could read as "all
    /// clear": whatever the verifier did not check is unverified, never a pass.
    ///
    /// **#821** added the payload. The bare variant forced one sentence on every cause ("a budget
    /// this run needed was spent") and named neither which budget nor what was left unproven, so the
    /// ending the operator actually saw could not be acted on. `budget` names the allowance and
    /// `unproven` names the goal — `None` only where the caller genuinely has no goal text (a child's
    /// tool spend), so the sentence degrades honestly instead of inventing one.
    BudgetExhausted {
        /// Which allowance ran out, in the operator's words ("refusal budget", "tool budget").
        budget: &'static str,
        /// What was demanded and never proved, when the caller knows.
        unproven: Option<String>,
    },
    /// #441: a child hit the **child progress bound** (wall clock or total tool calls) and was given
    /// its one no-tools write-up turn. The run still produced a usable PARTIAL report — the harness
    /// note is appended to it for the lead — so this is a bound stop, **not** a harness error. It is
    /// deliberately distinct from [`Self::EndTurn`]: a child that was stopped must never read as one
    /// that finished its work. The carried [`crate::child_bound::Bound`] is the counters at the
    /// boundary that tripped, so the lead-facing note can name them without re-deriving them.
    ChildBound(crate::child_bound::Bound),
    /// #960: a **read-only** helper's own fence refused a `Bash` program for the second time, so it
    /// was ended there instead of being left to try a third spelling.
    ///
    /// Distinct from [`Self::ChildBound`] because the cause and the cure are different: nothing was
    /// spent and nothing stalled — this helper cannot run a program at all, and no different
    /// spelling of the command will change that. The lead must read it as "not done, and the fix is
    /// another type", which is exactly what the ending's note says. `refusals` is the fence's own
    /// count, so the two are tellable apart from a single stray refusal that the helper worked
    /// around.
    ///
    /// #960: the helper's own read-only fence refused EVERY call of three replies in a row, so
    /// nothing was getting through and the run was ended. A single refusal, or two with successes
    /// between them, is not this: for a reading word only the LINE is refused and the next spelling
    /// usually works.
    ///
    /// The fence's refusals are **not** errors to repair: they are the fence working, which is why
    /// this ending is not a harness failure and carries the report as it stands.
    FenceEnded {
        /// How many refusals the fence issued in total before the run was ended.
        refusals: u8,
    },
    /// §4.4 (#543): the reply was **degenerate** (unusable as an answer — the operator ruling's six
    /// classes), it was discarded and the turn retried once, and the retry was degenerate too. No
    /// compaction was involved: the reply was removed, not summarised. The carried class is the
    /// **retry's** class — the last thing that went wrong — so the visible error names what the
    /// second reply did; the first discard is in the debug log.
    Degenerate(crate::degenerate::DegenerateClass),
    /// #658: the model kept emitting tool calls whose **arguments** would not parse. Unlike
    /// [`Self::Degenerate`], which discards a bad *answer* and re-asks blindly once, this fault is
    /// repairable: each round the model is told which call, which argument, and what the parser
    /// said. `rounds` is how many corrections were spent before the budget ran out and `calls` is
    /// how many malformed calls the whole run produced, so a supervisor or a benchmark can tell
    /// this dead path from a finished run and count it.
    ///
    /// Deliberately a distinct variant from [`Self::Degenerate`]: reusing the degenerate class
    /// would report "the retry was unusable too", which is a different story — nothing was retried
    /// blindly here, and the number of corrections is the fact an operator needs.
    MalformedToolCalls {
        /// Corrective rounds spent before the run's budget was exhausted.
        rounds: u32,
        /// Malformed tool calls counted over the whole run.
        calls: u32,
    },
    /// #649 (A.2 rung 4): the done-check could not settle the turn in **code** — the task's own
    /// acceptance surface does not prove the goal from this run's call log — and no judge answered
    /// either. The missing rung is named, so "the judge never voted" is a fact the operator and a
    /// harness can count instead of an undifferentiated "not verified".
    ///
    /// Deliberately distinct from [`Self::StopGatePrevented`], which means *the gate blocked twice*:
    /// here the gate may not have blocked at all, and what failed was the only authority that could
    /// have decided. **Never a pass** — an unproved goal with no judge is a refusal, not a
    /// self-certification.
    ///
    /// **#278**: reached only after the spent allowance was HELD once for the missing judge, so it
    /// is the end of a run that kept working past the outage rather than one the outage stopped.
    /// It maps to the same non-error stop reason as [`Self::BudgetExhausted`] for that reason: the
    /// budget is Jack's own infrastructure, not evidence about the work.
    JudgeUnreachable,
    /// **#833**: the turn ended **WAITING on CI** — the goals that were open cited CI runs that are
    /// real and still going, and nothing in another correction turn could have changed that.
    ///
    /// Not a failure and not a pass: the work is done as far as it can be until the runs conclude.
    /// Deliberately its own variant so a supervisor can tell "waiting for a pipeline" from "the gate
    /// blocked" and from "the budget ran out" — which is exactly the confusion that let forty-one
    /// refusal rounds end a healthy lane. Carries the runs, so the report names them instead of
    /// saying "something is unverified".
    Waiting {
        /// The runs being waited on, as the answering calls named them.
        runs: Vec<String>,
        /// **#91**: WHO is being waited on. The variant used to say it with `runs.is_empty()`
        /// alone, so the empty list carried two unrelated meanings — the turn that asked the
        /// OPERATOR (#915) and a turn that named no run of its own — and the footer claimed the
        /// operator for both. A lane with a monitor running and nothing asked of a person then ended
        /// "waiting on the operator" and sat idle until a human nudged it.
        on: WaitingOn,
    },
}

/// **#91**: who (or what) really ends the wait behind [`TurnOutcome::Waiting`].
///
/// Carried rather than inferred, because no downstream reader can tell these shapes apart from the
/// run list: more than one of them arrives with it empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitingOn {
    /// Something was **really put to the operator** — the reply ends by asking them, so their
    /// answer is the only thing that moves the turn.
    Operator,
    /// CI runs are in flight and cited; the names are the run ids in
    /// [`TurnOutcome::Waiting::runs`]. This is #833's shape and keeps its sentence verbatim.
    Ci,
    /// A watcher of ours or a live background child **will wake the session**; the names are the
    /// ones in [`TurnOutcome::Waiting::runs`]. Nothing is asked of a person.
    Watcher,
    /// Neither: nothing was asked and nothing of ours is armed. The turn ended with work still
    /// outstanding, and the next prompt is what resumes it — said plainly instead of promising a
    /// wake that does not exist.
    Outstanding,
}

/// **#91**: did this reply really **put something to the operator**?
///
/// The one question the footer must not guess. A reply can end "waiting" for the done-check's
/// purposes without asking anybody anything — [`crate::verify::is_waiting_turn`] also fires on a
/// reply that merely reports a failure — and the two used to be rendered identically, so lanes sat
/// idle until a human read the pane and nudged them.
///
/// Two vocabularies, both already trusted for this job: the interrogative/offer rule the
/// forward-intent nudge uses ([`crate::narration::asks_the_user`]) and the narrower
/// operator-as-actor list the done-check uses ([`crate::verify::WAITING_PHRASES`] — the one that
/// catches the `?`-less "please press Unlock"). Neither alone covers the reported shapes, so this
/// asks both rather than picking one and missing the other.
///
/// Scope is the FINAL PARAGRAPH, the same scope both of those uses: an earlier "?" is settled, and
/// a long report must not be classed as a question by its opening.
#[must_use]
pub fn waits_on_the_operator(reply: &str) -> bool {
    let paragraph = crate::narration::last_paragraph(reply);
    if paragraph.trim().is_empty() {
        return false;
    }
    if crate::narration::asks_the_user(reply) {
        return true;
    }
    let lower = paragraph.to_ascii_lowercase();
    crate::verify::WAITING_PHRASES
        .iter()
        .any(|needle| lower.contains(needle))
}

impl TurnOutcome {
    /// The one-line, plain-English reason this turn did not end normally, for the UI and the
    /// session transcript. `None` for a normal end and for a user abort (both render their own
    /// labels).
    ///
    /// `turns` is the run's turn count, so the turn-cap message can name the limit it hit.
    #[must_use]
    pub fn failure_detail(&self, turns: u32) -> Option<String> {
        match self {
            TurnOutcome::EndTurn | TurnOutcome::Aborted => None,
            TurnOutcome::MaxTurns => {
                Some(format!("stopped after {turns} turns (turn limit reached)"))
            }
            TurnOutcome::StopCondition(condition) => Some(condition.plain_english().to_string()),
            TurnOutcome::StopGatePrevented => Some(
                "the turn was ended by the verification gate (it blocked the turn twice)"
                    .to_string(),
            ),
            // #390 (a verification child's tool budget) and #647 (a run's done-check refusal
            // budget) both end here, so the sentence names a budget rather than only the tool one —
            // and stays honest that whatever went unchecked is unverified.
            //
            // **#821: the sentence must name WHICH budget and WHAT was left unproven.** The
            // operator's transcript ended on this bare sentence and it named neither, so the
            // operator could not tell a tool budget from a refusal allowance, nor what the run had
            // failed to show. Both halves ride the variant so no caller has to re-derive them.
            TurnOutcome::BudgetExhausted { budget, unproven } => Some(match unproven {
                Some(unproven) => format!(
                    "the run spent its {budget}; it stopped without proving {unproven}, which is \
                     therefore unverified"
                ),
                None => {
                    format!("the run spent its {budget}; anything it did not check is unverified")
                }
            }),
            // #441: the bound note on the child's report is the lead-facing reason; this sentence
            // says the same thing in the UI/transcript vocabulary. It must NOT read as a harness
            // failure: the child produced findings, it was stopped before it could finish.
            TurnOutcome::ChildBound(bound) => Some(format!(
                "the child hit the progress bound ({}) and was stopped; its report is partial",
                bound.reason
            )),
            // #960: the fence refused twice and the helper was ended there. Named as the fence
            // working — not a failure and not the helper's fault — and paired with the cure, so an
            // operator reading it knows the next move is a different type rather than a retry.
            TurnOutcome::FenceEnded { refusals } => Some(format!(
                "the helper tried to run a program the read-only fence refused {refusals} times and \
                 was stopped; a read-only helper runs no programs, so this work needs \
                 general-purpose"
            )),
            // §4.4 (#543): the reply was discarded and retried once; the retry was unusable too. The
            // sentence says both halves — the second reply is the one whose class is carried — so
            // the user reads why the turn produced no answer instead of a silent empty success.
            TurnOutcome::Degenerate(class) => Some(format!(
                "the model's reply was unusable ({}) and its retry was unusable too; the turn \
                 produced no answer",
                class.plain_english()
            )),
            // #658: says the dead path in the operator's terms — the model could not format its
            // arguments, corrections were spent, and no answer exists. Never reads as a finish.
            TurnOutcome::MalformedToolCalls { rounds, calls } => Some(format!(
                "the model issued {calls} tool call(s) whose arguments were malformed; {rounds} \
                 correction(s) did not fix it and the turn produced no answer"
            )),
            // #649 (A.2 rung 4): says the missing rung, not merely "not verified" — the code chain
            // looked at the task's own acceptance surface and the log does not reach it.
            //
            // #278: names the hold too. This ending is only reached after the spent allowance was
            // already handed back once for the missing judge, so the operator can see that the job
            // was held, not dropped, and that the gap is Jack's own authority rather than the work.
            TurnOutcome::JudgeUnreachable => Some(
                "no judge answered and the task's own acceptance surface does not prove the goal \
                 from this run (judge_unreachable); the turn was held once for the missing judge \
                 and is not verified"
                    .to_string(),
            ),
            // #833: the runs are named, so the reader can go and look. "Waiting" must not read as a
            // failure of the work — the work was done; whatever is being waited on simply has not
            // finished.
            //
            // #91: the operator is claimed ONLY where one is really being waited on. #915 read the
            // empty run list as "the operator is the wait", which was right for the turn that ends
            // by asking them and wrong for every other empty-list ending: a lane with a monitor
            // running, nothing asked of a person, still ended "waiting on the operator" and then sat
            // idle until a human nudged it. So the sentence branches on WHO is waited on, and the
            // non-operator arms name the real wait or say honestly that nothing will wake the turn.
            TurnOutcome::Waiting { runs, on } => match on {
                WaitingOn::Operator => Some(
                    "the turn is waiting on the operator; the work is done as far as it can be \
                     until they answer, and nothing is wrong"
                        .to_string(),
                ),
                // #833's own sentence, unchanged: the work was done, the pipeline has simply not
                // concluded, and the runs are named so the reader can go and look.
                WaitingOn::Ci => Some(format!(
                    "the turn is waiting on CI ({}); the work is done as far as it can be until {} \
                     conclude(s), and nothing is wrong",
                    runs.join(", "),
                    if runs.len() == 1 {
                        "that run"
                    } else {
                        "those runs"
                    }
                )),
                WaitingOn::Watcher if !runs.is_empty() => Some(format!(
                    "the turn ended with {} still running; it will wake the session when it \
                     reports, and nothing is wrong",
                    if runs.len() == 1 {
                        format!("a live watcher (`{}`)", runs[0])
                    } else {
                        format!("live watchers ({})", runs.join(", "))
                    }
                )),
                // The armer may name no id (nothing armed yet, or an armer that only counts), but
                // the child itself is still real, so the sentence stays true without a name.
                WaitingOn::Watcher => Some(
                    "the turn ended with a live watcher or background child still running; it will \
                     wake the session when it reports, and nothing is wrong"
                        .to_string(),
                ),
                // #738: the operator read the old sentence ("work still outstanding; nothing was
                // put to anyone and no watcher is armed") and it meant nothing to him and said
                // nothing about what he could do. The footer now speaks to a reader, not to the
                // stop gate: it names the state and the one action that resumes the work.
                WaitingOn::Outstanding => Some(
                    "the turn ended with work left to do — reply to continue and it picks up from \
                     there"
                        .to_string(),
                ),
            },
        }
    }
}

impl StopCondition {
    /// The plain-English one-liner for this gate. Deliberately disjoint from the wire token in
    /// [`Self`]'s `Debug` (and from every spelling in the renderer's vocabulary): the user reads a
    /// sentence, not an enum variant.
    #[must_use]
    pub fn plain_english(&self) -> &'static str {
        match self {
            StopCondition::StreamedToolCallLost => {
                "the model asked to use a tool but its tool call did not arrive"
            }
            StopCondition::NarratedToolCall => {
                "the model described a tool call but did not make one"
            }
            // #680: says BOTH halves — what was observed (actions, no change) and what the
            // loop did about it — because "stopped" without a reason reads like a crash. The
            // threshold is deliberately not spelled as a number here: it lives in one constant,
            // and a sentence that repeated it would drift the moment the constant moved.
            StopCondition::NoProgress => {
                "the run kept taking actions but changed nothing, so it was stopped instead of \
                 being left to loop"
            }
            // #782 item 3: the escalation ladder's top rung, reached only after an informed
            // re-plan named these rows, gave their reasons, and they still failed. It reads as
            // the verdict rather than repeating the list — the report line above it has the rows
            // and what each tried — and says plainly that re-planning again would re-word them.
            StopCondition::SubtaskExhausted => {
                "its subtasks failed again after being re-planned once with their reasons \
                 attached; nothing else was ready, so the turn ended instead of planning over \
                 them a third time"
            }
            // #318 item 5: the forced stop, reached only when the evidence has proven this
            // signature dead — several runs ended stuck on it and not one ever cleared it — and
            // the model picked a real action on it anyway. Names both halves (what was known and
            // what the loop did) and does not spell the threshold as a number: it lives in
            // `reasoning_stops::MIN_DEAD_PROOFS`.
            StopCondition::ForcedStop => {
                "this failure is a proven dead end — earlier runs ended stuck on it and none \
                 ever cleared it — so the run was stopped instead of trying another action on it"
            }
        }
    }
}

/// A named stop-gate condition the loop halts on (plan §3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopCondition {
    /// A streamed turn reported a tool-use stop but carried no tool call. The wire dropped
    /// the call (the vLLM `no_stream_toolcalls` failure mode, seen as `end_turn`/text with
    /// no `tool_use`). The loop stops and surfaces it rather than ending as if the turn
    /// were complete, or blindly retrying.
    StreamedToolCallLost,
    /// The model narrated a tool action and ended the turn without emitting the call
    /// (narrate-and-stop). Detected directly so the loop can stop instead of issuing a
    /// second model call to recover.
    NarratedToolCall,
    /// #680: the run kept taking actions and stopped changing anything. Raised by
    /// [`crate::stall_terminate`] after consecutive rounds that left the workspace untouched:
    /// the loop's only exit is a turn with no tool call, so a model that keeps calling tools
    /// never reaches it, and the run would otherwise spend its whole budget thrashing.
    ///
    /// A stop **condition** rather than a new [`TurnOutcome`] variant on purpose: the ending this
    /// produces is an ordinary named stop, so the UI footer, the `stream-json` reason and the
    /// memory label all carry it without a second vocabulary to keep in step.
    NoProgress,
    /// #782 item 3, the top of the escalation ladder: a subtask was marked failed with its reason,
    /// an informed re-plan named it and its reason, and it failed again — with nothing else ready.
    ///
    /// A stop **condition** rather than a new [`TurnOutcome`] variant for the same reason
    /// [`Self::NoProgress`] gives: the UI footer, the `stream-json` reason and the memory label all
    /// already carry any condition, so the escalation inherits the whole vocabulary instead of
    /// teaching four more match sites a new word. What differs from `NoProgress` is the source of
    /// the judgement: that one counts the main thread's own dead rounds, this one is the pool
    /// saying the graph itself has nothing left.
    SubtaskExhausted,
    /// #318 item 5, rule (1): the **forced stop**. The stop-evidence store holds enough dead
    /// proofs for this signature ([`crate::reasoning_stops::MIN_DEAD_PROOFS`]) with no fixable
    /// proof at all, and the model picked a real action on it, so the run was ended as a give-up
    /// rather than spent retrying a failure the evidence already proves unsolvable.
    ///
    /// A stop **condition** rather than a new [`TurnOutcome`] variant for the same reason
    /// [`Self::NoProgress`] gives: the UI footer, the `stream-json` reason and the memory label all
    /// already carry any condition, so the forced stop inherits the whole vocabulary instead of
    /// teaching four more match sites a new word. Its caller is gated on its own switch
    /// ([`crate::reasoning_stops::ENV_REASONING_STOPS_FORCE`], default OFF), which is where the
    /// job can actually be ended; the decision itself only returns a
    /// [`crate::reasoning_stops::StopVerdict::ForceStop`].
    ForcedStop,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #290: every failed outcome names itself in plain English; a normal end and a user abort do
    /// not (they have their own labels). The detail must never be a wire spelling (#145).
    #[test]
    fn a_failed_outcome_names_its_cause_in_plain_english() {
        let lost = TurnOutcome::StopCondition(StopCondition::StreamedToolCallLost)
            .failure_detail(1)
            .expect("a stop-gate names its cause");
        assert!(
            lost.contains("tool call did not arrive"),
            "the lost-call shape must say what happened: {lost}"
        );

        let narrated = TurnOutcome::StopCondition(StopCondition::NarratedToolCall)
            .failure_detail(1)
            .expect("a stop-gate names its cause");
        assert!(narrated.contains("did not make one"), "{narrated}");

        let capped = TurnOutcome::MaxTurns
            .failure_detail(8)
            .expect("the turn cap names itself");
        assert!(capped.contains("8 turns"), "{capped}");

        let prevented = TurnOutcome::StopGatePrevented
            .failure_detail(3)
            .expect("the verification gate names itself");
        assert!(
            prevented.contains("verification gate"),
            "the prevented turn says which gate ended it: {prevented}"
        );

        let forced = TurnOutcome::StopCondition(StopCondition::ForcedStop)
            .failure_detail(1)
            .expect("a stop-gate names its cause");
        assert!(
            forced.contains("dead end"),
            "the forced stop says the failure was proven dead: {forced}"
        );

        assert_eq!(TurnOutcome::EndTurn.failure_detail(1), None);
        assert_eq!(TurnOutcome::Aborted.failure_detail(1), None);

        // The #145 rule: no enum/debug/wire spelling may leak into displayed text.
        for detail in [lost, narrated, capped, prevented, forced] {
            for wire in [
                "streamed_tool_call_lost",
                "narrated_tool_call",
                "forced_stop",
                "StreamedToolCallLost",
                "NarratedToolCall",
                "ForcedStop",
                "MaxTurns",
                "StopGatePrevented",
                "end_turn",
            ] {
                assert!(
                    !detail.contains(wire),
                    "the failure detail must be plain English, found `{wire}` in: {detail}"
                );
            }
        }
    }

    /// #915: the CI wait must not render as `waiting on CI ()` — that claimed a run that did not
    /// exist and hid who really had to answer.
    ///
    /// #91: and the operator must be claimed ONLY where one is genuinely being waited on. The list
    /// is empty on both the operator turn and a watcher/outstanding turn, so an empty list alone
    /// must no longer be read as "the operator".
    #[test]
    fn the_sentence_claims_only_the_operator_who_is_really_being_waited_on() {
        let operator = TurnOutcome::Waiting {
            runs: Vec::new(),
            on: WaitingOn::Operator,
        }
        .failure_detail(1)
        .expect("waiting is not a normal end");
        assert!(
            operator.contains("waiting on the operator"),
            "the operator turn names who is being waited on: {operator}"
        );
        assert!(
            !operator.contains("CI"),
            "no CI wait may be claimed with no run: {operator}"
        );
        assert!(!operator.contains("()"), "no empty brackets: {operator}");

        // An armed watcher with nothing asked of a person: NOT the operator, and it names the wait.
        let watched = TurnOutcome::Waiting {
            runs: vec!["Poll build5 (gate923)".to_string()],
            on: WaitingOn::Watcher,
        }
        .failure_detail(1)
        .expect("waiting is not a normal end");
        assert!(
            !watched.contains("the operator"),
            "nothing was asked, so the operator must not be claimed: {watched}"
        );
        assert!(
            watched.contains("Poll build5 (gate923)"),
            "the live watcher is named: {watched}"
        );
        assert!(
            watched.contains("wake the session"),
            "it says what the wait will do: {watched}"
        );

        // Nothing asked and nothing armed: says so, and names what resumes it.
        let outstanding = TurnOutcome::Waiting {
            runs: Vec::new(),
            on: WaitingOn::Outstanding,
        }
        .failure_detail(1)
        .expect("waiting is not a normal end");
        assert!(
            !outstanding.contains("the operator"),
            "the operator must not be claimed: {outstanding}"
        );
        // #381: whoever resumes must be NAMED. #738 re-worded this arm for a reader — the resumer
        // is now the operator's reply rather than a "next prompt" — so the check follows the new
        // wording: the reply is the named resumer, and the sentence says the work picks up from it.
        assert!(
            outstanding.contains("reply"),
            "who resumes is named, as #381 requires: {outstanding}"
        );

        // The CI arm is unchanged: the run is named, and it says which sort of wait this is.
        let ci = TurnOutcome::Waiting {
            runs: vec!["w1".to_string()],
            on: WaitingOn::Ci,
        }
        .failure_detail(1)
        .expect("waiting is not a normal end");
        assert!(ci.contains("waiting on CI (w1)"), "{ci}");
        assert!(ci.contains("that run"), "one run is 'that run': {ci}");
    }

    /// #91: the predicate the operator claim is gated on. It must be TRUE for the shapes that
    /// really hand the turn to a person and FALSE for the shapes that only REPORT — the reported
    /// lane endings ("WebSearch failed: 429 rate limited", "no runner on the repo") told nobody to
    /// wait for the model's own conclusion.
    #[test]
    fn only_a_real_hand_off_counts_as_waiting_on_the_operator() {
        // TRUE: the interrogative form, with and without a `?` that closes the reply.
        assert!(waits_on_the_operator("Want me to also run the suite?"));
        assert!(waits_on_the_operator(
            "Both files are read. Say the word and I'll dig into the causes."
        ));
        // TRUE: the ?-less operator-as-actor form the narrower list exists for.
        assert!(waits_on_the_operator(
            "The login form is behind the lock screen. Please press Unlock in the console."
        ));

        // FALSE: a plain report of a failure — the reported shape.
        assert!(!waits_on_the_operator(
            "WebSearch failed: 429 rate limited, no results came back, so the release notes are \
             not in hand yet."
        ));
        assert!(!waits_on_the_operator(
            "The repo has no self-hosted runner, so Actions will not start."
        ));

        // FALSE: the `?`/offer that streamed up in an EARLIER paragraph is settled; only the final
        // paragraph, where a reply says what comes next, decides.
        assert!(!waits_on_the_operator(
            "I read both files. Would you like a summary?\n\n\
             The suite already passed and nothing else is needed."
        ));

        assert!(!waits_on_the_operator(""));
    }
}
