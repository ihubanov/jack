//! #804 acceptance: a stale task's goals must not survive a new operator ask.
//!
//! The defect, measured on one operator session: the done-check re-demanded an old, finished
//! task's goals (decrypt a GPG archive, read a password out of `info.txt`) for days, while the
//! operator was asking about something else. 23 refusals and 36 `[empty-reply]` nudges in a single
//! session, and the old task's checks re-run on almost every turn.
//!
//! The cause is a disagreement inside one mechanism. The ledger that owns the goal list is keyed on
//! the **latest** real user turn, so a new ask resets it — but the statement the goals were DERIVED
//! from was the `messages`'s **first** user turn. On a long session `messages` is the whole
//! transcript, so that first turn is the session's first ask, forever. Every new ask therefore
//! reset the ledger and then immediately re-derived the old task's goals under the new key.
//!
//! These rows pin the two halves the issue names: the goals follow the CURRENT ask, and an empty
//! reply to a verify steer ends the goal as "could not verify" instead of nudging again.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use jack_core::testing::{bound_monitor_windows, SharedStub, StubProvider, StubToolRunner};
use jack_core::verify::{
    CriteriaDeriver, DerivedCriterion, TaskStatement, ToolCall, DEFAULT_MAX_REFUSALS,
};
use jack_core::{
    Agent, AgentConfig, DispatchMode, DispatchSettings, TurnObserver, VerificationSettings,
    EMPTY_REPLY_RETRY_MAX,
};
use jack_dynmem::{Effort, JudgeTransport, YesNoCheck};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The finished task whose goals kept being re-demanded. Deliberately carries words the later ask
/// does not ("gpg", "decrypt", "info.txt"), so a steer citing it is unmistakable.
const OLD_TASK: &str =
    "decrypt the gpg archive to a plain tar.bz2 and read the password out of info.txt";

/// The later, unrelated ask — the thing the operator actually wanted.
const NEW_ASK: &str = "report the download and disk status";

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn assistant(text: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

/// A turn that came back with NOTHING — the shape a model answers a steer it cannot satisfy with.
fn empty_turn() -> Vec<Event> {
    vec![Event::MessageStop {
        stop_reason: StopReason::EndTurn,
    }]
}

fn tool_turn(id: &str, name: &str, input: Value) -> Vec<Event> {
    vec![
        Event::ToolCallDelta {
            id: id.into(),
            name: Some(name.into()),
            arguments_json: input.to_string(),
        },
        Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn tool_definition(name: &str) -> ToolDefinition {
    ToolDefinition {
        name: name.into(),
        description: format!("the {name} tool"),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

fn bash(command: &str) -> Value {
    serde_json::json!({ "command": command })
}

fn text_of(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The harness feedback turns inserted into the transcript — never the operator's own words.
fn meta_feedback(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .filter(|message| message.is_meta && message.role == Role::User)
        .map(text_of)
        .collect()
}

/// A judge that passes every axis, so a row that steers steered on the goal list and not on a
/// probability.
struct PermissiveJudge;

impl JudgeTransport for PermissiveJudge {
    fn judge(
        &self,
        _context: &Value,
        checks: &BTreeMap<String, YesNoCheck>,
        _effort: Option<Effort>,
        _timeout_ms: u64,
    ) -> Option<BTreeMap<String, f64>> {
        Some(checks.keys().map(|key| (key.clone(), 0.95)).collect())
    }
}

/// A deriver whose goal NAMES the request it was shown, and cites nothing — so the goal can never
/// be proved from the log and the gate always has something to refuse.
///
/// Naming the request is the whole instrument: the row then asserts *which task* the goals describe
/// by reading the goal text, rather than trusting a counter.
#[derive(Default)]
struct NamingDeriver {
    seen: Mutex<Vec<String>>,
}

impl NamingDeriver {
    fn asked(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

impl CriteriaDeriver for NamingDeriver {
    fn derive(
        &self,
        request: &str,
        _task: &TaskStatement,
        _calls: &[ToolCall],
    ) -> Option<Vec<DerivedCriterion>> {
        self.seen.lock().unwrap().push(request.to_string());
        Some(vec![DerivedCriterion::citing(
            format!("a result for: {request}"),
            None,
        )])
    }
}

#[derive(Default)]
struct Recorder {
    verdicts: Mutex<Vec<(String, String, String)>>,
}

impl TurnObserver for Recorder {
    fn text_delta(&self, _text: &str) {}
    fn text_done(&self) {}
    fn tool_call(&self, _call_id: &str, _name: &str, _input: &Value) {}
    fn tool_result(
        &self,
        _call_id: &str,
        _content: &Value,
        _outcome: Option<&Value>,
        _is_error: bool,
    ) {
    }

    fn stop_gate_verdict(&self, axis: &str, decision: &str, _score: Option<f64>, reason: &str) {
        self.verdicts.lock().unwrap().push((
            axis.to_string(),
            decision.to_string(),
            reason.to_string(),
        ));
    }
}

fn steers(recorder: &Recorder) -> Vec<String> {
    recorder
        .verdicts
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, decision, _)| decision == "block")
        .map(|(_, _, reason)| reason.clone())
        .collect()
}

fn settings() -> VerificationSettings {
    VerificationSettings {
        gate: true,
        confirm: true,
        done_check: true,
        max_refusals: DEFAULT_MAX_REFUSALS,
        stop_gate_relay: false,
        // #814: off, so these rows measure #804's scoping on the shipped rules.
        goal_kinds: false,
        refusal_evidence: false,
        skip_verified: false,
        pregate_tools: Vec::new(),
        maintenance_paths: Vec::new(),
        ci_waiting: false,
        // #906: off, so these rows keep measuring #804 alone and not the waiting end.
        waiting_end: false,
        waiting_headless: false,
        declared_unmet: false,
    }
}

fn agent(provider: SharedStub, deriver: Arc<NamingDeriver>) -> Agent {
    let config = AgentConfig {
        verify: settings(),
        dispatch: DispatchSettings {
            mode: DispatchMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    Agent::new(Box::new(provider), config)
        .with_tools(
            vec![tool_definition("Bash")],
            Box::new(StubToolRunner::returning("ok")),
        )
        .with_verify_judge(Some(Arc::new(PermissiveJudge) as Arc<dyn JudgeTransport>))
        .with_criteria_deriver(Some(deriver as Arc<dyn CriteriaDeriver>))
}

// --- row 1: the goals follow the CURRENT ask, not the session's first -------------------------

/// The issue's defect in miniature. The transcript carries an older, finished ask, then a new one.
/// The goals derived at the done-claim must describe the NEW ask.
///
/// This is a long folded session compressed to three messages: what matters is only that the
/// transcript's FIRST user turn is not the one being worked on, which is exactly the state a
/// 1942-message session reaches.
#[tokio::test]
async fn a_new_ask_is_not_refused_for_the_previous_tasks_goals() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Bash", bash("du -sh /var/tmp")))
            .with_script(text_turn(
                "The download is 4.1 GiB and the disk has 61 GiB free.",
            )),
    );
    let deriver = Arc::new(NamingDeriver::default());
    let recorder = Recorder::default();

    // `OLD_TASK` is the transcript's first user turn; `NEW_ASK` is the last. Only the last is being
    // worked on now.
    let result = agent(provider.clone(), deriver.clone())
        .run_with(
            vec![
                user(OLD_TASK),
                assistant("Decrypted and the password is read."),
                user(NEW_ASK),
            ],
            Some(&recorder),
        )
        .await
        .expect("the run completes");

    // The deriver must have been shown the ask being worked on.
    let asked = deriver.asked();
    assert!(
        !asked.is_empty(),
        "the done-check derived goals for this claim"
    );
    assert!(
        asked[0].contains(NEW_ASK),
        "the goals are derived from the CURRENT ask, not the session's first: {asked:?}"
    );

    // And no steer may cite the old task. #821 raised the shipped allowance from 1 to 3, so the
    // count is no longer the fact this row is about — the SCOPE is. Every steer the run hands back
    // must be the new ask's, and there must be no more of them than the allowance.
    let steers = steers(&recorder);
    assert!(!steers.is_empty(), "the new ask was demanded: {steers:?}");
    assert!(
        steers.len() <= DEFAULT_MAX_REFUSALS as usize,
        "the steer count stays inside the allowance: {steers:?}"
    );
    for steer in &steers {
        assert!(
            steer.contains(NEW_ASK),
            "the refusal quotes the new ask's goal: {steer}"
        );
        assert!(
            !steer.contains("gpg") && !steer.contains("info.txt"),
            "the finished GPG task's goal is not re-demanded: {steer}"
        );
    }

    let _ = result;
}

// --- row 2: an empty reply to a steer ends that goal as "could not verify" --------------------

/// The model answers the steer with nothing. That goal must END — recorded as unverified — instead
/// of being nudged a second time, which is the `[empty-reply]` half of the issue (36 of them).
#[tokio::test]
async fn an_empty_reply_to_a_steer_ends_it_as_could_not_verify() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            // Real work, then a done-claim the deriver can never satisfy: the goal cites nothing.
            // TWO commands, because the execution-evidence pre-check refuses a run of a single one
            // before the criteria are ever consulted — and this row is about the criteria steer.
            .with_script(tool_turn("c1", "Bash", bash("gpg --decrypt archive.gpg")))
            .with_script(tool_turn("c2", "Bash", bash("sha256sum archive.tar.bz2")))
            .with_script(text_turn("Done, the archive is decrypted."))
            // The replies to the steers: NOTHING at all, each time.
            //
            // #430: script one for EVERY round the silence ladder walks. The stub's dry tail
            // (nothing scripted) is a stop-reason-less TRANSPORT empty, and #430 ends a burst of
            // those on its own retry ladder ("a transport-empty burst spent its retry ladder")
            // instead of counting them toward the silence bound. A single scripted empty therefore
            // stopped measuring this row's steer ending and measured the transport ladder instead.
            // `EMPTY_REPLY_SILENCES` is the bound the run has to reach, and the gate re-steers
            // after each empty until it does.
            .with_script(empty_turn())
            .with_script(empty_turn())
            .with_script(empty_turn()),
    );
    let deriver = Arc::new(NamingDeriver::default());
    let recorder = Recorder::default();

    let result = agent(provider.clone(), deriver.clone())
        .run_with(vec![user(OLD_TASK)], Some(&recorder))
        .await
        .expect("the run completes");

    let feedback = meta_feedback(&result.messages);
    // The row is about the empty answer ENDING the goal instead of being nudged indefinitely.
    //
    // It used to be one turn: with the allowance at 1 the steer's own `refusals >= budget` held
    // immediately, so the very first empty reply ended the run. #821 raised the allowance to 3, so
    // the end-on-steer arm is gated on the budget being spent and the empty reply now walks #813's
    // `[empty-reply]` ladder (3 tries) before it. What the row asserts is therefore the ENDING, not
    // the absence of nudges: every harness turn is a steer carrying the goal, and the run ends on
    // the empty reply instead of looping — which is the 36-empty-turns fault this row was filed for.
    assert!(!feedback.is_empty(), "the goal was steered: {feedback:?}");
    assert!(
        feedback.iter().all(|one| one.contains("Not verified yet")),
        "every harness turn is a steer for the goal: {feedback:?}"
    );
    // Bounded: the ladder is walked once, not repeated per refusal. Three tries plus the steer.
    assert!(
        feedback.len() <= EMPTY_REPLY_RETRY_MAX as usize + 1,
        "the empty reply is nudged at most the ladder's length, then ends: {feedback:?}"
    );

    // The goal is not silently dropped: the run says it could not be verified.
    let reason = result
        .verified_reason
        .as_deref()
        .expect("the run records why it stopped unverified");
    assert!(
        reason.contains("steer"),
        "the ending names the empty reply to the steer: {reason}"
    );
    assert!(
        !result.verified,
        "nothing closed the goal, so the turn is not verified"
    );
    assert!(
        !steers(&recorder).is_empty(),
        "the goal was demanded and then never proved, which is the recorded fact"
    );
}

// --- row 3: a long, folded session still resets on a new ask ---------------------------------

/// The issue's own third row, and the shape the operator actually hit: a **long folded session**.
///
/// Row 1 compresses that to three messages. This one is the real thing — many turns, a folded
/// monitor digest carrying the harness's own `[monitor-digest "` header, and harness meta turns
/// interleaved — so the row would still catch a regression that only appears once the transcript is
/// big enough for the first ask to be far away and for folding to have happened.
///
/// The digest is load-bearing twice over: it is what a folded session really looks like, and it
/// marks the harness's own words, so the NEW ask is keyed on the operator's own words even though
/// a digest follows it. #702 row 1: that digest is built through the REAL write path
/// (`bound_monitor_windows`), which writes it as its own block under a typed record — the fixture
/// pins what production writes, not a hand-made block.
/// One monitor window in the shape the lead's history ACTUALLY holds (#564): the drain's fold
/// header, then `render`'s own `[monitor …]` line, then the folded body.
fn monitor_window(description: &str, body: &str) -> String {
    format!(
        "[background subagent monitor-{description}-1 (\"{description}\") update]\n\
         [monitor \"{description}\" output]\n\
         {body}\n\
         folded: full report retained as evidence"
    )
}

/// The folded digest a long session's history really carries, built through the REAL write path.
///
/// #702 row 1: `bound_monitor_windows` no longer splices the digest into the surrounding text —
/// it splits the text block and writes the digest as its OWN block, claimed by a typed
/// `TranscriptEvent::MonitorDigest` record. A fixture that hand-wrote `[monitor-digest "…"]` into
/// an operator's text block would pin a shape production does not write (and no typed boundary at
/// all), which is the defect this row exists to catch. So the history is folded the way a long
/// session folds it, and the digest is whatever the write path writes.
///
/// `MONITOR_WINDOWS_KEPT + 1` windows of one watch: the oldest is evicted, so a digest is written.
fn fold_a_long_session(messages: &mut [Message], description: &str) {
    let windows: Vec<String> = (0..=3)
        .map(|i| monitor_window(description, &format!("chunk {i} of the download log")))
        .collect();
    let last = messages.len() - 1;
    let operator_ask = match &mut messages[last].content[0] {
        ContentBlock::Text { text } => std::mem::take(text),
        other => panic!("expected the operator's text block, got {other:?}"),
    };
    // #702 row 3 / Finding 2: the bound's eligibility test is the producer's typed `Reported`
    // record (`fold_background_reports` writes it immediately after its report text), NOT
    // `is_meta`. The record is what makes this block harness-authored, so `bound_monitor_windows`
    // really does elide the oldest window and write the typed digest production writes.
    messages[last].content = vec![
        ContentBlock::Text { text: operator_ask },
        ContentBlock::Text {
            text: windows.join("\n\n"),
        },
        ContentBlock::Event(jack_provider::TranscriptEvent::Reported {
            id: format!("monitor-{description}-1"),
            block_index: Some(1),
        }),
    ];
    bound_monitor_windows(messages);
}

#[tokio::test]
async fn a_long_folded_session_still_resets_the_goals_on_a_new_ask() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Bash", bash("df -h /var/tmp")))
            .with_script(text_turn("61 GiB free on /var/tmp.")),
    );
    let deriver = Arc::new(NamingDeriver::default());
    let recorder = Recorder::default();

    // The session's day-one ask, its work, then a long tail of the same task — enough that the
    // first turn is nowhere near the end.
    let mut messages = vec![
        user(OLD_TASK),
        assistant("Decrypted; the password is in info.txt."),
    ];
    for i in 0..20 {
        messages.push(user(&format!("step {i}: still on the archive")));
        messages.push(assistant(&format!("step {i} done.")));
    }
    // A harness turn the model must not mistake for an ask, then the operator's NEW ask, whose
    // history carries a folded digest the way a folded session does.
    messages.push(Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: "The turn continues: address this.".into(),
        }],
        is_meta: true,
        origin: Origin::Legacy,
    });
    messages.push(user(NEW_ASK));
    fold_a_long_session(&mut messages, "watch the download");
    // The fixture pins what production writes: the digest is its own block, claimed by the typed
    // record, so the transcript is in the typed format and the boundary is typed at the source.
    let digests = messages
        .iter()
        .flat_map(|message| &message.content)
        .filter(|block| matches!(block, ContentBlock::Event(_)))
        .count();
    assert!(
        digests > 0,
        "the real write path wrote a typed digest record for the evicted window"
    );

    let result = agent(provider.clone(), deriver.clone())
        .run_with(messages, Some(&recorder))
        .await
        .expect("the run completes");

    let asked = deriver.asked();
    assert!(!asked.is_empty(), "the done-check derived goals");
    // The prior meta turn and the digest must not be mistaken for the ask: the derivation is on the
    // operator's own words.
    assert!(
        asked[0].starts_with(NEW_ASK),
        "a long folded session still derives from the NEW ask, and cuts the digest: {asked:?}"
    );
    assert!(
        !asked[0].contains("monitor-digest"),
        "the folded digest is not part of the task: {asked:?}"
    );

    // And the goals are the new ask's, not the day-one task's, however long the tail was. As in
    // row 1 the count follows the allowance (#821 raised it to 3); every steer must be scoped to
    // the new ask.
    let steers = steers(&recorder);
    assert!(!steers.is_empty(), "the new ask was demanded: {steers:?}");
    assert!(
        steers.len() <= DEFAULT_MAX_REFUSALS as usize,
        "the steer count stays inside the allowance: {steers:?}"
    );
    for steer in &steers {
        assert!(
            !steer.contains("gpg") && !steer.contains("info.txt"),
            "20 turns of the old task later, its goals are still not re-demanded: {steer}"
        );
    }

    let _ = result;
}

// --- row 4: an empty reply loop ENDS inside the bound (#94 / gl#892) -------------------------

/// The reported defect: the gate refused, the refusal was fed back, the provider answered with an
/// empty 200, and the gate refused again. 80 blocks in 16 minutes and the run never ended.
///
/// The mechanism was a guard, not a missing counter. The end was gated on the empty reply being a
/// **steer** (`is_verify_steer` matches a meta turn ending with `VERIFY_STEER_TAIL`), on the theory
/// that the gate refuses every empty before it, so the last empty in any run is a steer. But the
/// gate only refuses what it can JUDGE, and a zero-block turn carries nothing to judge. So after
/// the third empty the gate declined to extend, the extension came back empty as well, no steer was
/// pushed, and the kick-out condition demanded a state the provider had stopped producing.
/// `empty_refusals` climbed past the budget with nothing reading it.
///
/// This row runs a provider that answers EVERYTHING with nothing, which is the reported shape, and
/// asserts the run terminates inside the bound rather than spinning. Before the fix it needed a
/// turn cap to stop; the bounded `turns` assertion is what makes a regression fail loudly instead
/// of hanging the suite.
#[tokio::test]
async fn an_empty_reply_loop_ends_inside_the_bound() {
    let provider = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn("c1", "Bash", bash("gpg --decrypt archive.gpg")))
            .with_script(tool_turn("c2", "Bash", bash("sha256sum archive.tar.bz2")))
            .with_script(text_turn("Done, the archive is decrypted."))
            // Then NOTHING, every time — the gateway blip that does not clear.
            .with_script(empty_turn())
            .with_script(empty_turn())
            .with_script(empty_turn())
            .with_script(empty_turn())
            .with_script(empty_turn())
            .with_script(empty_turn())
            .with_script(empty_turn())
            .with_script(empty_turn()),
    );
    let deriver = Arc::new(NamingDeriver::default());
    let recorder = Recorder::default();
    let budget = settings().max_refusals.max(1);

    let result = agent(provider.clone(), deriver.clone())
        .run_with(vec![user(OLD_TASK)], Some(&recorder))
        .await
        .expect("the run completes rather than spinning");

    // The bound is the whole point. The claim turn + the commands, then at most `budget` empties,
    // and a few turns of slack for the gate's own corrections — nowhere near the 80 of the report.
    let limit = budget + 8;
    assert!(
        result.turns <= limit,
        "the run ends inside the bound ({} turns, limit {limit}) — it does not spin",
        result.turns
    );

    // It ends as an unverified run that says why, not as a clean finish.
    assert!(!result.verified, "nothing closed the goal");
    let reason = result
        .verified_reason
        .as_deref()
        .expect("the run records why it stopped unverified");
    assert!(
        reason.contains("empty reply"),
        "the ending names the empty replies: {reason}"
    );
}
