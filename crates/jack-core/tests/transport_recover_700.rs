//! #700: an UNATTENDED lane must auto-continue once after its whole transport ladder is spent.
//!
//! Measured on the spec lane (2026-12-21 12:21Z-14:18Z): 9 turns ended on `action=end-transport`
//! after the 7-step ladder (`4 × action=retry` then `3 × action=escape-empty`, ~188-208 s of wall
//! time), and **6 of those 9** had a working route again within 5-35 s of the ending — the ladder
//! simply stopped too soon, so the lane sat idle until a human nudged it. The other 2 sat through a
//! ~10 minute outage with a human nudge in between.
//!
//! So after the fast ladder (#621) and the escape ladder (#169) are exhausted, an unattended or
//! headless run gets ONE automatic continue after a longer backoff
//! (`EMPTY_TRANSPORT_RECOVERIES_MAX`) instead of ending the turn. An attended interactive session is
//! unchanged: a reader is present to say "go on", and the `unattended || headless` split is
//! deliberate.
//!
//! Every row here drives the REAL agent loop over the real wire adapter with a replaying transport,
//! and the waits are capped through `JACK_RETRY_WAIT_CAP_MS` / `JACK_EMPTY_ESCAPE_BASE_MS` so the
//! ladder is walked at millisecond scale. The schedule constants themselves are pinned by the unit
//! test `the_single_transport_recovery_wait_outlasts_the_measured_blip` in `jack-core`.

use std::collections::VecDeque;
use std::io::{BufRead, Cursor};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::{Agent, AgentConfig, DispatchSettings, TurnOutcome, TurnVerdict};
use jack_provider::debug::DebugSink;
use jack_provider::{
    build_provider, ContentBlock, Message, Origin, ProviderError, Role, Transport, WireRequest,
    ADAPTER_NAMES,
};

/// The transport-failure empty exactly as the wire delivers it: a healthy `message_start`, then
/// `message_stop` — no `message_delta`, so no stop reason ever arrives, and no content block in
/// between. Inline, so a product test need not read the pruned `conformance/` tree.
const EMPTY_NOREASON: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-empty-700\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":26850,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// A normal text answer, used as the auto-continue's recovery.
const TEXT_TURN: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-text-700\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":24290,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"},\
     \"index\":0}\n",
    "\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n",
    "\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\
     \"usage\":{\"input_tokens\":24290,\"output_tokens\":3,\"cache_creation_input_tokens\":0,\
     \"cache_read_input_tokens\":2560}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// A [`Transport`] that replays a queue of SSE bodies, one per `stream()` call, and counts them.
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

/// How many retries the FAST ladder spends before the escape ladder takes over.
const TRIES: usize = jack_core::EMPTY_REPLY_RETRY_MAX as usize;
/// How many escape rounds an unattended run spends after the fast ladder.
const ESCAPES: usize = jack_core::EMPTY_ESCAPE_ROUNDS as usize;
/// How many empty model calls the WHOLE pre-#700 ladder costs: the first ask, every fast retry,
/// every escape round (an escape `continue`s and issues a model call, so it costs one too).
const LADDER_CALLS: usize = 1 + TRIES + ESCAPES;
/// How many automatic continues one turn may spend after the ladder (the shipped bound is
/// `EMPTY_TRANSPORT_RECOVERIES_MAX`; spelled as a literal here so these rows COMPILE on the
/// pre-fix tree and can go RED on the behaviour they grade rather than on a missing symbol).
const RECOVERIES: usize = 1;

/// Serialises the rows below: `jack_provider::debug::install` is process-wide and FIRST-WINS, and
/// the debug-line row wants a deterministic view of the lines ONE turn wrote.
static SERIAL: Mutex<()> = Mutex::new(());

/// A [`DebugSink`] that keeps every line the process logged.
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(message.to_string());
    }
}

/// Install the recorder once for this test binary and hand back the shared sink.
fn recorder() -> Arc<LineRecorder> {
    static ONCE: std::sync::Once = std::sync::Once::new();
    static SINK: std::sync::OnceLock<Arc<LineRecorder>> = std::sync::OnceLock::new();
    ONCE.call_once(|| {
        let sink = Arc::new(LineRecorder::default());
        let _ = jack_provider::debug::install(Arc::clone(&sink) as Arc<dyn DebugSink>);
        let _ = SINK.set(sink);
    });
    Arc::clone(SINK.get().expect("the sink is installed above"))
}

/// A shorthand for the shared recorder, for the rows that assert on log lines.
fn lines_from(sink: &LineRecorder, since: usize) -> Vec<String> {
    sink.0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .skip(since)
        .cloned()
        .collect()
}

/// Build an agent whose transport replays `bodies`, returning the shared call counter.
///
/// `unattended` / `headless` are the two halves of the `#169`-style gate the recovery is bound by.
fn agent_over(
    bodies: impl IntoIterator<Item = String>,
    unattended: bool,
    headless: bool,
) -> (Agent, Arc<AtomicUsize>) {
    // #621: the fast ladder spans 110 s (5/15/30/60 s) and the escape ladder another ~56 s, and
    // these rows walk BOTH to their end. `JACK_RETRY_WAIT_CAP_MS` caps each `retry_sleep_default`
    // wait (#297) and `JACK_EMPTY_ESCAPE_BASE_MS` shortens the escape rungs, so the rows stay
    // millisecond-scale. The shipped schedule is pinned by the unit tests in `jack-core`.
    std::env::set_var("JACK_RETRY_WAIT_CAP_MS", "1");
    std::env::set_var("JACK_EMPTY_ESCAPE_BASE_MS", "1");
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ReplayTransport {
        bodies: Mutex::new(bodies.into_iter().map(String::into_bytes).collect()),
        calls: Arc::clone(&calls),
    };
    // Resolve the adapter by NAME through the shipped selection path: the wire name is not
    // something a shipped file may say (publish-voice-gate).
    let provider = build_provider(ADAPTER_NAMES[0], "http://localhost", Box::new(transport))
        .expect("the default adapter builds");
    let agent = Agent::new(
        provider,
        AgentConfig {
            model: "org/DeepSeek-V4.1-Flash".into(),
            unattended,
            dispatch: DispatchSettings {
                headless,
                ..Default::default()
            },
            ..Default::default()
        },
    );
    (agent, calls)
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// THE FIX: a burst LONGER than the whole retry budget, followed by a success, must auto-continue
/// with backoff instead of ending the turn.
///
/// The script is one empty body for every call the pre-#700 ladder spends (`LADDER_CALLS`), and
/// the answer on the next one. On main the turn ends after the last ladder call
/// (`action=end-transport`, `BudgetExhausted`), so the answering call is never made and this row
/// is RED on the call count; with the fix one automatic continue runs and the answer lands.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_burst_longer_than_the_ladder_auto_continues_and_recovers() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut bodies: Vec<String> = (0..LADDER_CALLS)
        .map(|_| EMPTY_NOREASON.to_string())
        .collect();
    bodies.push(TEXT_TURN.to_string());
    let (agent, calls) = agent_over(bodies, true, false);

    let result = agent
        .run(vec![user("carry on with the task")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        LADDER_CALLS + 1,
        "the turn must spend ONE automatic continue after the whole ladder and land the answer on \
         it — main ends at {LADDER_CALLS} calls and idles until a human nudges it"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the recovery answered, so the turn ends cleanly instead of on the transport ending"
    );
    assert_eq!(
        result.verdict("org/DeepSeek-V4.1-Flash"),
        TurnVerdict::Success,
        "the recovered answer is the turn's real answer"
    );
    let last = result
        .messages
        .iter()
        .rev()
        .find(|m| m.role == Role::Assistant)
        .expect("an assistant message");
    match &last.content[0] {
        ContentBlock::Text { text } => assert_eq!(text, "ok"),
        other => panic!("expected the recovery's text, got {other:?}"),
    }
    // The continuation the ladder already re-establishes must reach the model, and in the same
    // shape the escape ladder uses (merged into the trailing user turn, never a second user turn).
    let escaped = result.messages.iter().any(|m| {
        m.content.iter().any(|block| match block {
            ContentBlock::Text { text } => text.contains("[empty-reply/escaped]"),
            _ => false,
        })
    });
    assert!(
        escaped,
        "the continuation must reach the model rather than only a sleep"
    );
    let roles: Vec<Role> = result.messages.iter().map(|m| m.role).collect();
    for pair in roles.windows(2) {
        assert_ne!(
            pair[0], pair[1],
            "two consecutive turns share a role, which the wire rejects: {roles:?}"
        );
    }
}

/// The same gate's other half: a HEADLESS run gets the recovery too, for the same reason.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn a_headless_burst_longer_than_the_ladder_auto_continues() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut bodies: Vec<String> = (0..LADDER_CALLS)
        .map(|_| EMPTY_NOREASON.to_string())
        .collect();
    bodies.push(TEXT_TURN.to_string());
    let (agent, calls) = agent_over(bodies, false, true);

    let result = agent
        .run(vec![user("carry on with the task")])
        .await
        .expect("turn runs");

    assert_eq!(calls.load(Ordering::SeqCst), LADDER_CALLS + 1);
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}

/// The bound: the auto-continue happens AT MOST ONCE per turn, and the ending it leaves after that
/// still names the transport allowance AND counts the recovery (or the ending is uncountable).
///
/// A permanently dead gateway therefore costs the ladder plus exactly one more model call and ends
/// — never an overnight loop.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn the_auto_continue_is_spent_only_once_and_the_ending_names_it() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sink = recorder();
    let start = sink
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    // More empties than the whole ladder plus every allowed recovery: the transport runs dry to an
    // empty body, which would blur "the bound ended it" into "the replay ran out".
    let (agent, calls) = agent_over(
        (0..LADDER_CALLS + RECOVERIES + 2).map(|_| EMPTY_NOREASON.to_string()),
        true,
        false,
    );

    let result = agent
        .run(vec![user("carry on with the task")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        LADDER_CALLS + RECOVERIES,
        "the recovery is bounded: the ladder, then at most EMPTY_TRANSPORT_RECOVERIES_MAX more \
         calls, and the turn then ends"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted {
            budget: jack_core::EMPTY_TRANSPORT_BUDGET,
            unproven: None,
        },
        "a spent transport burst still ends naming the transport failures, never a clean EndTurn"
    );

    let lines = lines_from(&sink, start);
    let continues: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("action=continue-transport"))
        .collect();
    assert_eq!(
        continues.len(),
        RECOVERIES,
        "the auto-continue is logged where it is decided, exactly the bounded number of times: \
         {continues:?}"
    );
    assert!(
        continues[0].contains("recovery=1/1"),
        "the continuation line names which recovery it is: {}",
        continues[0]
    );
    let ending = lines
        .iter()
        .rev()
        .find(|line| line.contains("action=end-transport"))
        .unwrap_or_else(|| panic!("the ending is logged: {lines:?}"));
    assert!(
        ending.contains("recoveries=1/1"),
        "the end-transport line must reflect the new attempt or the ending is uncountable: {ending}"
    );
    assert!(
        ending.contains(&format!("retries={TRIES}/{TRIES}"))
            && ending.contains(&format!("escapes={ESCAPES}/{ESCAPES}")),
        "and it still carries the two spent ladders: {ending}"
    );
}

/// The attended control: a reader IS present, so the shipped ending is byte-for-byte unchanged —
/// no auto-continue, no extra call.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn an_attended_transport_burst_still_ends_without_an_auto_continue() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let mut bodies: Vec<String> = (0..LADDER_CALLS)
        .map(|_| EMPTY_NOREASON.to_string())
        .collect();
    bodies.push(TEXT_TURN.to_string());
    let (agent, calls) = agent_over(bodies, false, false);

    let result = agent
        .run(vec![user("carry on with the task")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        TRIES + 1,
        "an attended turn keeps the shipped ladder only: no escape and no auto-continue"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted {
            budget: jack_core::EMPTY_TRANSPORT_BUDGET,
            unproven: None,
        },
        "an attended burst still ends naming the transport failures"
    );
}
