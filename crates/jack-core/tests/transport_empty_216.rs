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

use std::collections::VecDeque;
use std::io::{BufRead, Cursor};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::verify::VerificationSettings;
use jack_core::{Agent, AgentConfig, TurnOutcome, TurnVerdict};
use jack_provider::{
    build_provider, ContentBlock, Message, ProviderError, Role, Transport, WireRequest,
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
    // The ladder is bounded, so a permanently empty stream still terminates. `EndTurn` is the RIGHT
    // ending here and not a bug: the gate had nothing to judge (zero blocks, every round), so it
    // never refused and nothing was left claimed-but-unproved. A clean end is exactly what an
    // exhausted gate looks like when there was no claim in the first place.
    let ceiling = 1 + jack_core::EMPTY_REPLY_RETRY_MAX as usize;
    assert!(
        calls <= ceiling,
        "the retry ladder must stay bounded or the fix is a hang: {calls} model call(s) against a \
         ceiling of {ceiling}"
    );
    // NOT `verified: false`. `verified` answers "was this turn a clean, non-handoff finish" and is
    // computed from the turn SHAPE, not from the gate ever having judged anything — so an all-empty
    // run that ends is still `verified: true` with `verified_reason: None`. Pinning that here would
    // pin a verify-semantics question this row is not about; the bound below is what it is about.
    assert_eq!(result.outcome, TurnOutcome::EndTurn);
}
