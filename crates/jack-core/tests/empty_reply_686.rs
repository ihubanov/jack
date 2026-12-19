//! #686: an empty model reply (HTTP 200, zero output tokens, no tool call) must never end a turn
//! silently.
//!
//! The reported cell was a fleet switched to another model during an outage: the first call of
//! every turn returned `200` with `output_tokens=0`, and the TUI turn simply ended — no text, no
//! notice, no error. The `-p` surface already refused that shape (#193), but the interactive turn
//! had no equivalent: the loop ended `EndTurn` with nothing to show, which on screen is
//! indistinguishable from a turn that finished normally.
//!
//! These tests drive the REAL agent loop over the real wire adapter with a stub transport, so the
//! retry and the named ending are exercised without egress.

use std::collections::VecDeque;
use std::io::{BufRead, Cursor};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::{Agent, AgentConfig, EmptyTurn, TurnObserver, TurnOutcome, TurnVerdict};
use jack_provider::{
    AnthropicWire, ContentBlock, Message, ProviderError, Role, Transport, WireRequest,
};
use serde_json::Value;

/// The empty reply exactly as the wire delivers it: a healthy `message_start`, an `end_turn` stop,
/// and no content block in between.
const EMPTY_REPLY: &str =
    include_str!("../../../conformance/fixtures/provider/sse-empty-reply.sse");
/// A normal text answer, used as the retry's recovery.
const TEXT_TURN: &str = include_str!("../../../conformance/fixtures/provider/sse-text-turn.sse");

/// A [`Transport`] that replays a queue of SSE bodies, one per `stream()` call, and counts them.
///
/// The counter is an `Arc` shared with the test so the test can assert HOW MANY model calls the
/// loop spent — that is the observable difference between "retried once" and "retried forever".
struct ReplayTransport {
    bodies: Mutex<VecDeque<Vec<u8>>>,
    calls: Arc<AtomicUsize>,
}

impl Transport for ReplayTransport {
    fn send(&self, _request: &WireRequest) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let body = self.bodies.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::new(Cursor::new(body)))
    }
}

/// Build an agent whose transport replays `bodies`, returning the shared call counter.
fn agent_over(bodies: impl IntoIterator<Item = String>) -> (Agent, Arc<AtomicUsize>) {
    agent_over_config(bodies, AgentConfig::default())
}

/// As [`agent_over`], with the caller's own [`AgentConfig`] fields applied over the model.
fn agent_over_config(
    bodies: impl IntoIterator<Item = String>,
    config: AgentConfig,
) -> (Agent, Arc<AtomicUsize>) {
    // #621: the fast ladder now spans 110 s (5/15/30/60 s), and these rows walk it to its end
    // with the shipped sleeper. `JACK_RETRY_WAIT_CAP_MS` already caps every `retry_sleep_default`
    // wait (#297), so cap it to 1 ms here: the count assertions stay a millisecond-scale check
    // instead of a two-minute one. The schedule itself is pinned by the unit test
    // `the_empty_transport_retry_schedule_spans_about_two_minutes`, which drives the ladder
    // through an injected sleeper and so sees the real rung values.
    std::env::set_var("JACK_RETRY_WAIT_CAP_MS", "1");
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ReplayTransport {
        bodies: Mutex::new(bodies.into_iter().map(String::into_bytes).collect()),
        calls: Arc::clone(&calls),
    };
    let provider = AnthropicWire::with_transport("http://localhost", Box::new(transport));
    let agent = Agent::new(
        Box::new(provider),
        AgentConfig {
            model: "Qwen3.8-Flash-Next".into(),
            ..config
        },
    );
    (agent, calls)
}

/// The prompt every case sends.
fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        is_meta: false,
    }
}

/// How many retries the ladder spends before the turn strands (`EMPTY_REPLY_RETRY_MAX` on the
/// product side). Every count below derives from it, so a budget change moved in one place here
/// cannot leave an arm pinning the old number.
///
/// #621: derived from the shipped constant — the ladder is one table now
/// (`EMPTY_REPLY_RETRY_WAITS_MS`), so this row moves with it instead of copying the old literal.
const TRIES: usize = jack_core::EMPTY_REPLY_RETRY_MAX as usize;

/// Serialises the two rows that mutate process-global environment.
///
/// `JACK_EMPTY_ESCAPE_BASE_MS` and `JACK_STALL_NOTIFY_CMD` are read from the environment by the
/// loop, and cargo runs these tests as threads of ONE process — so without this the "no channel is
/// configured" row could unset the variable the "channel receives the stall" row just set and the
/// pair would flake on scheduling rather than on the behaviour they pin.
static ENV_LOCK: Mutex<()> = Mutex::new(());

/// A [`TurnObserver`] that keeps only the harness's own plain-language notices.
///
/// The spent-ladder ending is a NOTICE, not transcript text: it belongs to the renderer rather than
/// the model, so a test that looked in `messages` for it would find nothing and pass or fail for
/// the wrong reason.
#[derive(Default)]
struct Notices {
    notices: Mutex<Vec<String>>,
}

impl Notices {
    /// Everything the harness said, in order.
    fn all(&self) -> Vec<String> {
        self.notices.lock().unwrap().clone()
    }

    /// The row that says the turn is over — the only one §3.4's clause hangs off.
    fn ending_row(&self) -> Option<String> {
        self.all()
            .into_iter()
            .find(|text| text.contains("stopping the turn"))
    }
}

impl TurnObserver for Notices {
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
    fn notice(&self, text: &str) {
        self.notices.lock().unwrap().push(text.to_string());
    }
}

/// The empty reply is retried, and the retry's answer is what the turn returns.
///
/// This is part (a) of the issue: a 200-with-no-content must not END the turn on its first
/// appearance. The observed model answered empty once and could answer on a second ask, so the
/// turn owes it that ask.
#[tokio::test]
async fn an_empty_reply_is_retried_and_recovers() {
    let (agent, calls) = agent_over([EMPTY_REPLY.to_string(), TEXT_TURN.to_string()]);

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the second call answered, so exactly one retry was spent — a try that recovers must not \
         walk the rest of the ladder"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
    assert_eq!(
        result.verdict("Qwen3.8-Flash-Next"),
        TurnVerdict::Success,
        "the retry answered, so the turn is a real success"
    );
    // The recovered answer is the LAST assistant message, and it carries the retry's text.
    let last = result
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .expect("an assistant message");
    match &last.content[0] {
        ContentBlock::Text { text } => assert_eq!(text, "ok"),
        other => panic!("expected the retry's text, got {other:?}"),
    }
}

/// An empty reply every time ends the turn with a NAMED cause, never silently.
///
/// This is part (b): the whole ladder is spent, so the turn must stop — but it must stop with
/// something an operator can act on, which is what `verdict` and `empty_reply_error` supply.
#[tokio::test]
async fn a_second_empty_reply_ends_with_a_named_cause() {
    // Enough bodies for the first ask AND every retry: the transport serves an empty body once the
    // queue is exhausted, which would blur "the ladder ran" into "the replay ran out".
    let (agent, calls) = agent_over((0..=TRIES).map(|_| EMPTY_REPLY.to_string()));

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        TRIES + 1,
        "every call is empty, so the WHOLE ladder is spent — {TRIES} retries on top of the first \
         ask — and the turn then ends rather than re-asking forever"
    );
    assert_eq!(
        result.verdict("Qwen3.8-Flash-Next"),
        TurnVerdict::Empty(EmptyTurn::NoContent),
        "an empty final reply is never a success"
    );
    // The turn produced nothing: the final turn's own answer length is zero. This is the fact
    // `verdict` reads, and it is what separates this ending from a real answer that happens to be
    // short. Note the #313 CAP path returns early and appends nothing; the plain empty path falls
    // through to the assistant push, which is why `verdict` sees an empty assistant message and
    // names `NoContent`. `answer_chars` is the honest witness either way.
    assert_eq!(
        result.last_turn.answer_chars, 0,
        "the final turn carried no answer text"
    );
    // The visible error names the MODEL and the wire's own stop word — the two facts that separate
    // "the wrong model got routed" from "the model answered nothing".
    let named = result
        .last_turn
        .empty_reply_error(Some("Qwen3.8-Flash-Next"));
    assert!(
        named.contains("Qwen3.8-Flash-Next"),
        "the error must name the model: {named}"
    );
    assert!(
        named.contains("end_turn"),
        "the error must name the finish reason: {named}"
    );
    assert!(
        named.contains("no content") || named.contains("no text"),
        "the error must say the reply carried nothing: {named}"
    );
}

/// The retry must not put two user turns back-to-back on the wire.
///
/// This check runs before the assistant message is pushed, so `messages` still ends on the user's
/// own turn. Appending a second user message would produce a transcript the adapters reject — and
/// because the CLI assigns this history back to the session, the fault would be re-sent next turn.
#[tokio::test]
async fn the_empty_retry_keeps_the_transcript_alternating() {
    let (agent, _calls) = agent_over([EMPTY_REPLY.to_string(), TEXT_TURN.to_string()]);

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    let roles: Vec<Role> = result.messages.iter().map(|m| m.role).collect();
    for pair in roles.windows(2) {
        assert_ne!(
            pair[0], pair[1],
            "two consecutive turns share a role, which the wire rejects: {roles:?}"
        );
    }
    // The nudge itself is still there, merged into the user turn that carried the prompt.
    let nudged = result.messages.iter().any(|m| {
        m.content.iter().any(|block| match block {
            ContentBlock::Text { text } => text.contains("[empty-reply]"),
            _ => false,
        })
    });
    assert!(
        nudged,
        "the retry instruction must reach the model: {roles:?}"
    );
}

/// #169: on an UNATTENDED run a spent ladder must not end the turn — it backs off and re-fires.
///
/// The reported cell was an operator-authorized overnight lane: four empties 35 ms apart spent the
/// fast budget, the turn ended, and because nobody was at a keystroke nothing ever fired the
/// autonomous loop again — 4h47m of silence with the standing prompt unanswered.
///
/// This is the assertion that fails on main: main spends `EMPTY_REPLY_RETRY_MAX + 1` calls and
/// ends, so an unattended run could never make a call past that. Here the ladder is followed by
/// `EMPTY_ESCAPE_ROUNDS` backed-off escapes, so the run keeps going past the fast budget.
///
/// The wait is shortened through `JACK_EMPTY_ESCAPE_BASE_MS` rather than waiting the real ~56 s.
#[tokio::test]
async fn an_unattended_run_backs_off_and_re_fires_instead_of_ending() {
    // The base wait is read per escape, so set it before the first one and restore it after.
    let previous = std::env::var("JACK_EMPTY_ESCAPE_BASE_MS").ok();
    std::env::set_var("JACK_EMPTY_ESCAPE_BASE_MS", "1");

    let (agent, calls) = agent_over_config(
        // Enough empty bodies to cover the first ask, the whole fast ladder AND every escape: the
        // transport serves an empty body once the queue runs dry, which would blur "the escapes ran"
        // into "the replay ran out".
        (0..=(TRIES as u32 + jack_core::EMPTY_ESCAPE_ROUNDS)).map(|_| EMPTY_REPLY.to_string()),
        AgentConfig {
            unattended: true,
            ..Default::default()
        },
    );

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    let asked = calls.load(Ordering::SeqCst);
    assert!(
        asked > TRIES + 1,
        "an unattended run must spend calls PAST the fast ladder — main ends at {} and idles, this \
         made {asked}",
        TRIES + 1
    );
    // The escape walks its WHOLE bound before it is allowed to end, so the permanently-empty model
    // still terminates instead of looping forever.
    assert_eq!(
        asked,
        TRIES + 1 + jack_core::EMPTY_ESCAPE_ROUNDS as usize,
        "every escape round is spent, and then the turn ends on the bound"
    );
    assert_eq!(
        result.verdict("nvidia/Qwen3.8-Flash-Next-NVFP4"),
        TurnVerdict::Empty(EmptyTurn::NoContent),
        "the run still ends honestly: it stopped on a bound, it did not answer"
    );
    // The escape's own instruction reaches the model, and it is merged into the user turn rather
    // than pushed as a second consecutive one — the adapters reject that.
    let escaped = result.messages.iter().any(|m| {
        m.content.iter().any(|block| match block {
            ContentBlock::Text { text } => text.contains("[empty-reply/escaped]"),
            _ => false,
        })
    });
    assert!(escaped, "the escape continuation must reach the model");
    let roles: Vec<Role> = result.messages.iter().map(|m| m.role).collect();
    for pair in roles.windows(2) {
        assert_ne!(
            pair[0], pair[1],
            "two consecutive turns share a role, which the wire rejects: {roles:?}"
        );
    }

    match previous {
        Some(value) => std::env::set_var("JACK_EMPTY_ESCAPE_BASE_MS", value),
        None => std::env::remove_var("JACK_EMPTY_ESCAPE_BASE_MS"),
    }
}

/// #169: an ATTENDED session keeps the shipped ending — a reader is present to answer.
///
/// Without this row the escape could be widened to every session by accident and quietly change
/// what an operator sees at their own keyboard.
#[tokio::test]
async fn an_attended_run_still_ends_at_the_fast_ladder() {
    let (agent, calls) = agent_over_config(
        (0..=(TRIES as u32 + jack_core::EMPTY_ESCAPE_ROUNDS)).map(|_| EMPTY_REPLY.to_string()),
        AgentConfig {
            unattended: false,
            ..Default::default()
        },
    );

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        TRIES + 1,
        "no escape is spent when a reader is present"
    );
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}

/// #169 §3.4 / **E4**: an exhausted burst on an unattended run is SENT out of band, and the pane
/// row says so.
///
/// The reported run idled 4h47m because the halt existed only where nobody was looking. The pane
/// row alone is the same defect one layer down: with no reader, a notice in the transcript scrolls
/// past unseen. Core cannot know which push an install has, so the channel is a command and this
/// drives a real `/bin/sh` one that records its stdin — the stall, its model and its attempt count
/// must reach it, and the row must claim the send only because one happened.
// The env lock is a test-only window held deliberately across the await: the variables it guards
// must stay ours for the whole run, not just the setup.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn an_exhausted_unattended_burst_is_sent_out_of_band() {
    // Poison-tolerant: one failing row must not cascade into the sibling.
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_escape = std::env::var("JACK_EMPTY_ESCAPE_BASE_MS").ok();
    let previous_notify = std::env::var("JACK_STALL_NOTIFY_CMD").ok();
    std::env::set_var("JACK_EMPTY_ESCAPE_BASE_MS", "1");

    // A real channel: whatever arrives on stdin lands in this file.
    let sink = std::env::temp_dir().join(format!(
        "jack-169-stall-{}-{}.txt",
        std::process::id(),
        unique_suffix()
    ));
    let _ = std::fs::remove_file(&sink);
    std::env::set_var(
        "JACK_STALL_NOTIFY_CMD",
        format!("cat > '{}'", sink.display()),
    );

    let (agent, _calls) = agent_over_config(
        (0..=(TRIES as u32 + jack_core::EMPTY_ESCAPE_ROUNDS)).map(|_| EMPTY_REPLY.to_string()),
        AgentConfig {
            unattended: true,
            ..Default::default()
        },
    );

    let observer = Notices::default();
    let result = agent
        .run_with(vec![user("say something")], Some(&observer))
        .await
        .expect("turn runs");
    // §3.5: a spent burst is NOT a clean finish — it ends on the named allowance.
    assert!(
        matches!(
            &result.outcome,
            TurnOutcome::BudgetExhausted { budget, .. }
                if *budget == jack_core::EMPTY_EXHAUSTED_BUDGET
        ),
        "the run still ends, on the named empty allowance: {:?}",
        result.outcome
    );

    // The send is made BEFORE the row is written, so a claim in the row means a push landed: read
    // the sink first and the claim second, never the other way round.
    let sent = std::fs::read_to_string(&sink).unwrap_or_else(|err| {
        panic!(
            "no out-of-band send was observed at {}: {err}",
            sink.display()
        )
    });
    // What §3.4 names: the model, the attempt count and the cause.
    assert!(
        sent.contains("Qwen3.8-Flash-Next"),
        "the push must name the model: {sent}"
    );
    assert!(
        sent.contains("attempts="),
        "the push must carry the attempt count: {sent}"
    );
    assert!(
        sent.contains("stayed empty"),
        "the push must carry the cause: {sent}"
    );

    // The row and the send are one decision: it must not claim an escalation it did not make.
    let row = observer
        .ending_row()
        .unwrap_or_else(|| panic!("the ending row exists, got {:?}", observer.all()));
    assert!(
        row.contains("also sent out of band"),
        "the row must say the send happened, not leave it to be inferred: {row}"
    );

    let _ = std::fs::remove_file(&sink);
    restore("JACK_EMPTY_ESCAPE_BASE_MS", previous_escape);
    restore("JACK_STALL_NOTIFY_CMD", previous_notify);
}

/// #169 §3.4: with NO channel configured the ending must not pretend it escalated.
///
/// §3.4 makes the pane row the floor, and the failure this pins is a run that says "notified" on a
/// deployment that has nowhere to notify.
// The env lock is a test-only window held deliberately across the await: the variables it guards
// must stay ours for the whole run, not just the setup.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn an_unattended_burst_without_a_channel_says_the_row_is_the_floor() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_escape = std::env::var("JACK_EMPTY_ESCAPE_BASE_MS").ok();
    let previous_notify = std::env::var("JACK_STALL_NOTIFY_CMD").ok();
    std::env::set_var("JACK_EMPTY_ESCAPE_BASE_MS", "1");
    std::env::remove_var("JACK_STALL_NOTIFY_CMD");

    let (agent, _calls) = agent_over_config(
        (0..=(TRIES as u32 + jack_core::EMPTY_ESCAPE_ROUNDS)).map(|_| EMPTY_REPLY.to_string()),
        AgentConfig {
            unattended: true,
            ..Default::default()
        },
    );

    let observer = Notices::default();
    let result = agent
        .run_with(vec![user("say something")], Some(&observer))
        .await
        .expect("turn runs");
    // §3.5: a spent burst is NOT a clean finish — it ends on the named allowance.
    assert!(
        matches!(
            &result.outcome,
            TurnOutcome::BudgetExhausted { budget, .. }
                if *budget == jack_core::EMPTY_EXHAUSTED_BUDGET
        ),
        "the run still ends, on the named empty allowance: {:?}",
        result.outcome
    );

    let row = observer
        .ending_row()
        .unwrap_or_else(|| panic!("the ending row exists, got {:?}", observer.all()));
    assert!(
        row.contains("no out-of-band channel is configured"),
        "the ending must say the row is the floor: {row}"
    );
    assert!(
        !row.contains("also sent out of band"),
        "no channel is configured, so nothing was sent: {row}"
    );

    restore("JACK_EMPTY_ESCAPE_BASE_MS", previous_escape);
    restore("JACK_STALL_NOTIFY_CMD", previous_notify);
}

/// #169 §3.5 **E5**: consecutive empty-terminal bursts are BOUNDED, and the burst that spends the
/// bound RECOVERS from a fresh small request instead of ending.
///
/// The reported failure was an overnight idle loop: every burst escalated, every burst ended, and
/// the loop simply re-armed for the next one — so the run never stopped and never told anyone. The
/// operator's rule since is that a budget never stops the job, so a burst that finds the streak
/// already spent stops ending and instead spends a bounded number of RESEEDS
/// ([`EMPTY_RECOVER_ROUNDS`]), each clearing the transcript to the bare task.
///
/// The shape has two phases, and the first is why this is a LOOP: while the streak is under the
/// bound a burst still takes the ordinary ladder, falls through, and ENDS the turn (§3.3 re-queues
/// the continuation). So the first turn re-fires and ends; the turn after it arrives with the
/// streak already spent, and that one recovers in place — repeatedly, because a recovery continues
/// the turn — until the allowance is gone and the LAST burst ends with the stop sentence.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn the_refire_bound_is_reached_and_the_last_burst_stops() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_escape = std::env::var("JACK_EMPTY_ESCAPE_BASE_MS").ok();
    std::env::set_var("JACK_EMPTY_ESCAPE_BASE_MS", "1");
    std::env::remove_var("JACK_STALL_NOTIFY_CMD");

    // #621: the real call arithmetic. A turn walks the whole fast ladder (the first ask plus
    // `TRIES` retries), THEN every escape round — an escape round `continue`s and issues a model
    // call, so it costs one just like a retry does. Turns 1..`EMPTY_REFIRE_MAX` each pay that
    // ladder; the turn that reaches the bound then reseeds `EMPTY_RECOVER_ROUNDS` times before the
    // honest ending, one call each. The old `(1 + TRIES) * bursts` happened to equal 16 for a
    // three-rung ladder and silently stopped matching once the ladder became four.
    let ladder = 1 + TRIES as u32 + jack_core::EMPTY_ESCAPE_ROUNDS;
    let bursts = jack_core::EMPTY_REFIRE_MAX + jack_core::EMPTY_RECOVER_ROUNDS;
    let expected_calls = jack_core::EMPTY_REFIRE_MAX * ladder + jack_core::EMPTY_RECOVER_ROUNDS;
    let (agent, calls) = agent_over_config(
        (0..expected_calls).map(|_| EMPTY_REPLY.to_string()),
        AgentConfig {
            unattended: true,
            ..Default::default()
        },
    );

    // Run turns until one actually ends on the stop sentence. The bound is spent across turns, so
    // the turn that ends is not the first: it is the one that arrives with the streak already spent.
    let mut strikes: Vec<String> = Vec::new();
    let mut turns = 0;
    loop {
        turns += 1;
        assert!(
            turns <= bursts,
            "the run must end within one burst per turn, got {strikes:?}"
        );
        let observer = Notices::default();
        let result = agent
            .run_with(vec![user("say something")], Some(&observer))
            .await
            .expect("turn runs");
        // E5's other half: never a clean finish, never a silent one.
        assert!(
            matches!(result.outcome, TurnOutcome::BudgetExhausted { .. }),
            "turn {turns} is a bound stop, got {:?}",
            result.outcome
        );
        let rows: Vec<String> = observer
            .all()
            .into_iter()
            .filter(|text| text.contains("empty strike"))
            .collect();
        assert!(
            !rows.is_empty(),
            "turn {turns} must count the streak: {:?}",
            observer.all()
        );
        strikes.extend(rows);
        // The stop sentence is the terminator: it belongs to the last burst of the last turn.
        if strikes
            .last()
            .is_some_and(|row| row.contains(jack_core::EMPTY_REFIRE_CONSEQUENCE))
        {
            break;
        }
    }

    // Every burst to the end was spent, so nothing ended the run early.
    assert_eq!(
        strikes.len(),
        bursts as usize,
        "the run spends the whole allowance before ending: {strikes:?}"
    );
    // The recoveries are real: exactly EMPTY_RECOVER_ROUNDS reseeds, and the first of them is on
    // the burst that spends the bound (zero-indexed, so at EMPTY_REFIRE_MAX - 1).
    let recovered: Vec<usize> = strikes
        .iter()
        .enumerate()
        .filter(|(_, row)| row.contains("recovering from a fresh, small request"))
        .map(|(at, _)| at)
        .collect();
    assert_eq!(
        recovered.len(),
        jack_core::EMPTY_RECOVER_ROUNDS as usize,
        "the run reseeds a bounded number of times instead of ending: {strikes:?}"
    );
    assert_eq!(
        recovered.first().map(|at| *at as u32),
        Some(jack_core::EMPTY_REFIRE_MAX - 1),
        "recovery begins on the burst that spends the bound and not before: {strikes:?}"
    );
    // The stop sentence is on the final burst ALONE, so a recovery cannot read as the ending.
    assert_eq!(
        strikes
            .iter()
            .filter(|row| row.contains(jack_core::EMPTY_REFIRE_CONSEQUENCE))
            .count(),
        1,
        "only the final burst says the run stops: {strikes:?}"
    );
    // Each burst walked its own full ladder, so the reseeds were real calls and none were skipped.
    assert_eq!(
        calls.load(Ordering::SeqCst),
        expected_calls as usize,
        "every burst walks the ladder and each reseed costs model calls"
    );

    restore("JACK_EMPTY_ESCAPE_BASE_MS", previous_escape);
}

/// #169 §3.5 **E6**: an ANSWERED turn resets the streak, so a long run with sparse blips re-fires
/// forever while a run with no answer at all still stops.
///
/// Without the reset, two unrelated gateway blips an hour apart would spend a shared bound and stop
/// a perfectly healthy session — the bound would be a session age limit rather than a silence one.
#[allow(clippy::await_holding_lock)]
#[tokio::test]
async fn an_answered_turn_resets_the_refire_bound() {
    let _env = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let previous_escape = std::env::var("JACK_EMPTY_ESCAPE_BASE_MS").ok();
    std::env::set_var("JACK_EMPTY_ESCAPE_BASE_MS", "1");
    std::env::remove_var("JACK_STALL_NOTIFY_CMD");

    // #430: one TERMINAL burst of genuine empties costs the fast ladder AND the unattended escape
    // rungs after it: the transport serves an empty body once the queue runs dry, and a dry body
    // is a stop-reason-less TRANSPORT empty, which #430 ends on its own ladder instead of counting
    // toward the strike. Scripting only `1 + TRIES` bodies left the last escapes dry, so the
    // terminal turn took the transport ending and never reached `empty_strike`.
    let burst = 1 + TRIES as u32 + jack_core::EMPTY_ESCAPE_ROUNDS;
    // A turn's script must cover what that turn really spends. A turn arriving UNDER the bound spends
    // one burst and ends. A turn arriving with the streak spent does not end: it spends every reseed
    // (EMPTY_RECOVER_ROUNDS, one call each) and then one more burst to end. So the two empty turns
    // before the answer cost one burst, then one burst plus the recoveries, and the fresh burst
    // after the answer costs one burst again.
    let before_answer = burst + (burst + jack_core::EMPTY_RECOVER_ROUNDS);
    let mut bodies: Vec<String> = (0..before_answer)
        .map(|_| EMPTY_REPLY.to_string())
        .collect();
    // The answer sits after the two bursts and must clear the streak they built.
    bodies.push(TEXT_TURN.to_string());
    bodies.extend((0..burst).map(|_| EMPTY_REPLY.to_string()));
    let (agent, _calls) = agent_over_config(
        bodies,
        AgentConfig {
            unattended: true,
            ..Default::default()
        },
    );

    for _ in 0..jack_core::EMPTY_REFIRE_MAX {
        agent
            .run_with(vec![user("say something")], Some(&Notices::default()))
            .await
            .expect("turn runs");
    }
    // The answered turn is the reset: it is a plain success, on the same agent.
    let answered = agent
        .run_with(vec![user("say something")], Some(&Notices::default()))
        .await
        .expect("turn runs");
    assert_eq!(
        answered.outcome,
        TurnOutcome::EndTurn,
        "the answer concludes"
    );

    // A fresh burst therefore starts at one again, not at the bound.
    let observer = Notices::default();
    let after = agent
        .run_with(vec![user("say something")], Some(&observer))
        .await
        .expect("turn runs");
    assert!(matches!(after.outcome, TurnOutcome::BudgetExhausted { .. }));
    let strike = observer
        .all()
        .into_iter()
        .find(|text| text.contains("empty strike"))
        .unwrap_or_else(|| panic!("the streak is counted again: {:?}", observer.all()));
    assert!(
        strike.contains(&format!("1 of {}", jack_core::EMPTY_REFIRE_MAX)),
        "the answered turn reset the streak: {strike}"
    );
    assert!(
        !strike.contains(jack_core::EMPTY_REFIRE_CONSEQUENCE),
        "a fresh streak is not at its bound, so the run re-fires: {strike}"
    );

    restore("JACK_EMPTY_ESCAPE_BASE_MS", previous_escape);
}

/// Put an environment variable back the way the test found it.
fn restore(key: &str, previous: Option<String>) {
    match previous {
        Some(value) => std::env::set_var(key, value),
        None => std::env::remove_var(key),
    }
}

/// A suffix that separates this test's sink file from a concurrent run of it in another process.
fn unique_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
}
