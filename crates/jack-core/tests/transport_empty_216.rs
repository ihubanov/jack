//! #216: a transport-failure empty reply must be RETRIED, and the turn must survive it, even with
//! the verify gate armed.
//!
//! The reported cell (a 6-hour autonomous loop at round 751): the stream dropped with no content,
//! the loop correctly classified it — "transport failure, not an empty answer" — logged
//! `action=continue` and then `action=wait wait=4067ms`, and never re-sent. Seven seconds later the
//! stop path ended the turn and the run idled until a human typed "continue".
//!
//! Root cause: the `action=continue` log and the retry arm were both gated `!verify.gate` (#892
//! sends an armed-gate empty back to the GATE, which is right for a reply the gate can judge). An
//! empty reply with **no stop reason** carries zero blocks, so the gate has nothing to judge: it
//! answers `axis=U unreachable` and the turn ends on the first blip. Nothing was refused, so the
//! answer is to re-send — which this file pins.
//!
//! The sibling file `empty_stream_retry_725.rs` covers the same stream shape on an UNARMED gate.
//!
//! **#232**: #217 fixed this only for an empty that did NOT answer a verify steer, because
//! `transport_failure` was `stop_reason.is_none() && !steer`. That exclusion is the shape an
//! INTERACTIVE turn keeps producing: the gate refuses, the steer goes out, and the transport drops
//! the stream the steer's answer would have arrived on. `!steer` then called it a genuine empty,
//! skipped the ladder, spent the refusal counter and ended the turn with the retry the trace had
//! just logged never sent. The last row here pins the steer case.

use std::collections::VecDeque;
use std::io::{BufRead, Cursor};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::verify::VerificationSettings;
use jack_core::{Agent, AgentConfig, TurnOutcome, TurnVerdict};
use jack_provider::{
    build_provider, ContentBlock, Message, Origin, ProviderError, Role, Transport, WireRequest,
    ADAPTER_NAMES,
};

/// The empty stream exactly as the wire delivers it: a healthy `message_start`, then `message_stop`
/// — no `message_delta`, so no stop reason ever arrives, and no content block in between. This is
/// the transport-failure shape; inline, so a product test need not read the pruned `conformance/`
/// tree.
const EMPTY_NOREASON: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-empty-216\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":26850,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// A normal text answer, used as the retry's recovery.
const TEXT_TURN: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-text-216\",\"type\":\"message\",\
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

/// Build an agent with the verify gate ARMED — the reported configuration — whose transport replays
/// `bodies`, returning the shared call counter.
fn agent_over(bodies: impl IntoIterator<Item = String>) -> (Agent, Arc<AtomicUsize>) {
    // #621: the empty-transport ladder now spans 110 s (5/15/30/60 s) and these rows walk it to
    // its end. `JACK_RETRY_WAIT_CAP_MS` caps each `retry_sleep_default` wait (#297), so the rows
    // stay millisecond-scale; the schedule itself is pinned by the unit test
    // `the_empty_transport_retry_schedule_spans_about_two_minutes` in `jack-core`.
    std::env::set_var("JACK_RETRY_WAIT_CAP_MS", "1");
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
            verify: VerificationSettings {
                gate: true,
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

/// The harness's own verify steer (#804): a META user turn carrying `VERIFY_STEER_TAIL`, which is
/// the one stable marker `is_verify_steer` matches. Built here rather than derived by a real
/// refusal so the row runs on the exact wire shape and does not depend on a judge.
fn steer(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: text.to_string(),
        }],
        is_meta: true,
        origin: Origin::Legacy,
    }
}

/// The bug: with the gate armed, one transport-failure empty ended the turn with nothing sent.
///
/// The observable is the CALL COUNT — the second call is the retry, and it must exist at all — plus
/// the turn finishing on the retry's text. Before the fix this was 1 call and an ended turn.
#[tokio::test]
async fn a_transport_empty_under_the_gate_is_retried_and_recovers() {
    let (agent, calls) = agent_over([EMPTY_NOREASON.to_string(), TEXT_TURN.to_string()]);

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "the transport-failure empty must be re-sent: exactly one retry, and the retry's answer \
         ends the turn — under the armed gate this used to end on the first blip with no retry"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the retry answered, so the turn is a plain end and not a gate/unreachable stop"
    );
    assert_eq!(
        result.verdict("org/DeepSeek-V4.1-Flash"),
        TurnVerdict::Success,
        "the retry answered, so the turn is a real success"
    );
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

/// The bound still holds under the gate: the retries are spent, and THEN the turn ends. A fix that
/// retried forever would be a hang, not a fix.
#[tokio::test]
async fn a_persistent_transport_empty_still_ends_after_the_retries() {
    // One call plus every retry the ladder allows, all empty; a queue that runs dry replays an
    // empty body, which would blur "the ladder ran" into "the replay ran out", so it is sized.
    let (agent, calls) =
        agent_over((0..=jack_core::EMPTY_REPLY_RETRY_MAX).map(|_| EMPTY_NOREASON.to_string()));

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    let calls = calls.load(Ordering::SeqCst);
    assert!(
        calls > 1,
        "even when every retry fails, the turn must have re-sent at least once under the gate"
    );
    // The ladder is bounded, so a permanently empty stream still terminates — and #430 requires it
    // to end naming the allowance that actually stopped it: the gateway's transport failures, not
    // a refusal or silence budget the gate never spent (it had zero blocks to judge).
    let ceiling = 1 + jack_core::EMPTY_REPLY_RETRY_MAX as usize;
    assert!(
        calls <= ceiling,
        "the retry ladder must stay bounded or the fix is a hang: {calls} model call(s) against a \
         ceiling of {ceiling}"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted {
            budget: jack_core::EMPTY_TRANSPORT_BUDGET,
            unproven: None,
        },
        "a spent transport ladder ends naming the transport failures, not the refusal budget"
    );
}

// --- #232: the SAME fault when the empty answers a verify steer ------------------------------

/// The interactive shape: the gate refused, the steer went out on a META turn, and the transport
/// dropped the stream the answer would have arrived on.
///
/// `!steer` classified this as a genuine empty, so #217's ladder was skipped, `empty_refusals` was
/// spent and the turn ended with no retry — `action=continue` then `action=wait` in the trace and
/// nothing on the wire, which is exactly rounds 41 and 145 of the report. The retried call is the
/// whole observable: the second `stream()` must exist.
#[tokio::test]
async fn a_transport_empty_answering_a_steer_is_retried_and_recovers() {
    let (agent, calls) = agent_over([EMPTY_NOREASON.to_string(), TEXT_TURN.to_string()]);

    let result = agent
        .run(vec![
            user("check the opener change"),
            // The steer's own marker, so `is_verify_steer` matches this as harness feedback.
            steer("Not verified yet: the opener still hard-codes the URL. The turn continues."),
        ])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        2,
        "a steer whose stream dropped with no stop reason is a TRANSPORT failure, not a silent \
         model: it must be re-sent, and the turn must finish on the retry's answer"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the retry answered, so the turn ends cleanly rather than on the empty"
    );
    assert_eq!(
        result.verdict("org/DeepSeek-V4.1-Flash"),
        TurnVerdict::Success,
        "the retry answered, so the turn is a real success"
    );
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

/// The ladder still bounds the steer case, so the fix is not a loop: every attempt is a dropped
/// stream and the turn must still terminate inside `EMPTY_REPLY_RETRY_MAX` retries.
#[tokio::test]
async fn a_steered_transport_empty_still_ends_after_the_retries() {
    let (agent, calls) =
        agent_over((0..=jack_core::EMPTY_REPLY_RETRY_MAX).map(|_| EMPTY_NOREASON.to_string()));

    let result = agent
        .run(vec![
            user("check the opener change"),
            steer("Not verified yet: nothing proved it. The turn continues."),
        ])
        .await
        .expect("turn runs");

    let calls = calls.load(Ordering::SeqCst);
    let ceiling = 1 + jack_core::EMPTY_REPLY_RETRY_MAX as usize;
    assert!(
        calls > 1 && calls <= ceiling,
        "the steer ladder is retried but still bounded: {calls} call(s) against a ceiling of \
         {ceiling}"
    );
    // The gate had nothing to judge on any round (zero blocks), so #430 ends naming the transport
    // failures rather than a refusal budget, and not as a clean `EndTurn`.
    assert_eq!(
        result.outcome,
        TurnOutcome::BudgetExhausted {
            budget: jack_core::EMPTY_TRANSPORT_BUDGET,
            unproven: None,
        },
        "the steered transport ladder also ends naming the transport failures"
    );
}

// --- #430: three transport-empty rounds in a row must not end the turn -------------------------

/// The reported cell: rounds 19, 20 and 21 were each a transport-empty stream, the third ended the
/// turn (`action=end-verif`), and the footer blamed the refusal budget while only 3 of 5 refusals
/// had been used.
///
/// The contract pinned here is the first bug the issue names: a transport failure (no stop reason)
/// retries with backoff and does NOT end the turn — so three in a row, then a normal answer, must
/// reach the answer (four calls, ending `EndTurn`) rather than stopping on the third blip. And the
/// ending must never be named after the refusal budget, because the gate judged nothing.
#[tokio::test]
async fn three_empty_transport_streams_in_a_row_continue_and_do_not_blame_the_refusal_budget() {
    let (agent, calls) = agent_over([
        EMPTY_NOREASON.to_string(),
        EMPTY_NOREASON.to_string(),
        EMPTY_NOREASON.to_string(),
        TEXT_TURN.to_string(),
    ]);

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "each of the three transport-empty streams is re-sent and the fourth call's reply ends \
         the turn — the blip burst must not stop the job"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "three transport empties in a row continue and the turn ends on the answer that follows"
    );
    assert_eq!(
        result.verdict("org/DeepSeek-V4.1-Flash"),
        TurnVerdict::Success,
        "the recovered answer is a real success, not an empty ending"
    );
    let detail = result.outcome.failure_detail(0);
    assert!(
        detail
            .as_deref()
            .is_none_or(|d| !d.contains("refusal budget"))
            && !matches!(
                &result.outcome,
                TurnOutcome::BudgetExhausted { budget, .. } if *budget == "refusal budget"
            ),
        "a transport failure must never be reported as a spent refusal budget: {detail:?}"
    );
}
