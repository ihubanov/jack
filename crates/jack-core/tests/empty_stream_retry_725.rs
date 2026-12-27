//! #725: an empty stream — no content blocks and **no stop reason** — must be discarded and the
//! same request retried (the §4.4 degenerate-output rung, #543); once the bounded ladder is spent
//! the turn ends with the visible error.
//!
//! The reported cell: `stop_reason=none` with zero content, twice in one night, each time stalling a
//! lane mid-task. #686 owns the empty reply that carries a stop word (`end_turn`); this file is the
//! sibling shape where the stream simply ends, so the wire never says why.
//!
//! These tests drive the REAL agent loop over the real wire adapter with a replaying transport, so
//! the retry and the named ending are exercised without egress.

use std::collections::VecDeque;
use std::io::{BufRead, Cursor};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::{Agent, AgentConfig, EmptyTurn, TurnOutcome, TurnVerdict};
use jack_provider::{
    build_provider, ContentBlock, Message, Origin, ProviderError, Role, Transport, WireRequest,
    ADAPTER_NAMES,
};

/// The empty stream exactly as the wire delivers it: a healthy `message_start`, then `message_stop`
/// — no `message_delta`, so no stop reason ever arrives, and no content block in between.
///
/// INLINE, not `include_str!` of the fixture under `conformance/`: that tree is pruned from the
/// publish export (#242), so a product test embedding it cannot compile there (publish-surface
/// gate). The same recording is the source fixture for this text; the body is short enough to pin
/// here.
const EMPTY_NOREASON: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-empty-725\",\"type\":\"message\",\
     \"role\":\"assistant\",\"content\":[],\"model\":\"org/DeepSeek-V4.1-Flash\",\
     \"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":26850,\
     \"output_tokens\":0}}}\n",
    "\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n",
);

/// A normal text answer, used as the retry's recovery. Inline for the same reason as above.
const TEXT_TURN: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-text-725\",\"type\":\"message\",\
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

/// #843: the request ids the transport saw, in order — one entry per attempt.
type SeenIds = Arc<Mutex<Vec<Option<u64>>>>;

/// A [`Transport`] that replays a queue of SSE bodies, one per `stream()` call, and counts them.
struct ReplayTransport {
    bodies: Mutex<VecDeque<Vec<u8>>>,
    calls: Arc<AtomicUsize>,
    /// #843: every request id the transport was handed, in order. The retry must DIFFER from the
    /// request that produced the empty stream; a repeated id is a repeated request.
    ids: SeenIds,
}

impl Transport for ReplayTransport {
    fn send(&self, request: &WireRequest) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let id = request
            .headers
            .iter()
            .find(|(name, _)| name == "x-request-id")
            .and_then(|(_, value)| value.parse().ok());
        self.ids.lock().unwrap().push(id);
        let body = self.bodies.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::new(Cursor::new(body)))
    }
}

/// Build an agent whose transport replays `bodies`, returning the shared call counter.
fn agent_over(bodies: impl IntoIterator<Item = String>) -> (Agent, Arc<AtomicUsize>) {
    let (agent, calls, _ids) = agent_over_with_ids(bodies);
    (agent, calls)
}

/// [`agent_over`] that also hands back the request ids the transport saw, in order (#843).
fn agent_over_with_ids(
    bodies: impl IntoIterator<Item = String>,
) -> (Agent, Arc<AtomicUsize>, SeenIds) {
    // #621: the empty-transport ladder now spans 110 s (5/15/30/60 s) and these rows walk it to
    // its end. `JACK_RETRY_WAIT_CAP_MS` caps each `retry_sleep_default` wait (#297), so the rows
    // stay millisecond-scale; the schedule itself is pinned by the unit test
    // `the_empty_transport_retry_schedule_spans_about_two_minutes` in `jack-core`.
    std::env::set_var("JACK_RETRY_WAIT_CAP_MS", "1");
    let calls = Arc::new(AtomicUsize::new(0));
    let ids = Arc::new(Mutex::new(Vec::new()));
    let transport = ReplayTransport {
        bodies: Mutex::new(bodies.into_iter().map(String::into_bytes).collect()),
        calls: Arc::clone(&calls),
        ids: Arc::clone(&ids),
    };
    // Resolve the adapter BY NAME through the shipped selection path rather than naming the
    // concrete adapter type: this test ships in the publish export, and the wire name is not
    // something a shipped file may say (publish-voice-gate). `ADAPTER_NAMES[0]` is the default
    // adapter, so this builds exactly the same wire adapter the binary would.
    let provider = build_provider(ADAPTER_NAMES[0], "http://localhost", Box::new(transport))
        .expect("the default adapter builds");
    let agent = Agent::new(
        provider,
        AgentConfig {
            model: "org/DeepSeek-V4.1-Flash".into(),
            ..Default::default()
        },
    );
    (agent, calls, ids)
}

/// The prompt every case sends.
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

/// How many retries the ladder spends before the turn strands (`EMPTY_REPLY_RETRY_MAX` on the
/// product side). Every count below is derived from it, so a budget change moved in one place here
/// cannot leave an arm pinning the old number.
///
/// #621: taken from the shipped constant rather than a copied literal — the ladder is one table
/// (`EMPTY_REPLY_RETRY_WAITS_MS`) and this row must move with it.
const TRIES: usize = jack_core::EMPTY_REPLY_RETRY_MAX as usize;

/// Acceptance (a): the no-stop empty stream is discarded and the turn completes on the retry.
///
/// The observable is the CALL COUNT — the second call answered, so exactly one retry was spent and
/// the ladder was not walked to its end — plus the retry's text as the turn's answer.
#[tokio::test]
async fn an_empty_stream_is_retried_and_recovers() {
    let (agent, calls) = agent_over([EMPTY_NOREASON.to_string(), TEXT_TURN.to_string()]);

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
        result.verdict("org/DeepSeek-V4.1-Flash"),
        TurnVerdict::Success,
        "the retry answered, so the turn is a real success"
    );
    assert_eq!(
        result.last_turn.stop_reason,
        Some(jack_provider::StopReason::EndTurn),
        "`last_turn` describes the RETRY, which did carry a stop reason — the absence belonged to \
         the discarded first stream"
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
    // #725: the retry is COUNTED, so the exit summary / `jack vitals` can report it.
    let tally = agent.run_counters().empty_stream();
    assert_eq!(tally.retries, 1, "one retry must be counted");
    assert_eq!(
        tally.stranded, 0,
        "the retry recovered, so no turn ended on an empty stream"
    );
}

/// Acceptance (b): every stream empty ⇒ the turn ends once the whole ladder is spent, named.
#[tokio::test]
async fn a_second_empty_stream_ends_with_the_named_cause() {
    // Enough bodies for the first ask AND every retry: the transport serves an empty body once the
    // queue is exhausted, which would blur "the ladder ran" into "the replay ran out".
    let (agent, calls) = agent_over((0..=TRIES).map(|_| EMPTY_NOREASON.to_string()));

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
        result.verdict("org/DeepSeek-V4.1-Flash"),
        TurnVerdict::Empty(EmptyTurn::NoContent),
        "an empty final reply is never a success"
    );
    assert_eq!(
        result.last_turn.answer_chars, 0,
        "the final turn carried no answer text"
    );
    // The visible error must name the wire's own stop word — `none` is the whole diagnosis for this
    // shape: the provider never said why the stream ended.
    let named = result
        .last_turn
        .empty_reply_error(Some("org/DeepSeek-V4.1-Flash"));
    assert!(
        named.contains("stop_reason=none"),
        "the error must carry the wire's stop word: {named}"
    );
    assert!(
        named.contains("before a stop reason"),
        "the error must say the stream ended before a stop reason: {named}"
    );
    // The counters are the other half of the report: every try spent, one turn stranded.
    let tally = agent.run_counters().empty_stream();
    assert_eq!(tally.retries, TRIES as u32, "every spent try is counted");
    assert_eq!(
        tally.stranded, 1,
        "the last retry was empty too, so the turn is counted as stranded"
    );
}

/// The retry must not put two user turns back-to-back on the wire (#686's rule, same path).
#[tokio::test]
async fn the_empty_stream_retry_keeps_the_transcript_alternating() {
    let (agent, _calls) = agent_over([EMPTY_NOREASON.to_string(), TEXT_TURN.to_string()]);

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

/// #843 acceptance (a): the retry must be a DIFFERENT request, not the same bytes re-sent.
///
/// The reported defect is a retry loop over an identical request: the endpoint answered an empty
/// stream, and Jack asked again with the very same input, so a gateway that keyed anything on the
/// request answered the same way. Every attempt must therefore carry its own `x-request-id`.
#[tokio::test]
async fn every_attempt_carries_a_fresh_request_id() {
    // Two empty streams then an answer: enough attempts to see more than one retry.
    let (agent, _calls, ids) = agent_over_with_ids([
        EMPTY_NOREASON.to_string(),
        EMPTY_NOREASON.to_string(),
        TEXT_TURN.to_string(),
    ]);

    agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    let seen = ids.lock().unwrap().clone();
    assert!(
        seen.len() >= 2,
        "the fault must have been retried at least once: {seen:?}"
    );
    assert!(
        seen.iter().all(Option::is_some),
        "every attempt must carry a request id: {seen:?}"
    );
    let mut unique = seen.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(
        unique.len(),
        seen.len(),
        "a retried attempt must not reuse the id of the attempt before it: {seen:?}"
    );
}

/// #843 acceptance (b): all retries failing reports a TRANSPORT failure, not an empty answer.
///
/// "The stream ended before a stop reason" is the wire saying nothing arrived — not a model that
/// considered the prompt and declined. The two want different operator responses (re-run/continue
/// vs. fix the model), so the ending must name the transport and say the turn can be continued.
#[tokio::test]
async fn an_exhausted_ladder_reports_a_transport_failure() {
    let (agent, _calls) = agent_over((0..=TRIES).map(|_| EMPTY_NOREASON.to_string()));

    let result = agent
        .run(vec![user("say something")])
        .await
        .expect("turn runs");

    let named = result
        .last_turn
        .empty_reply_error(Some("org/DeepSeek-V4.1-Flash"));
    assert!(
        named.contains("transport failure"),
        "the ending must name the transport, not the model's answer: {named}"
    );
    assert!(
        named.contains("can be continued"),
        "the ending must say the work survives, so the operator re-runs: {named}"
    );
    assert!(
        !named.contains("declined"),
        "a no-stop-reason stream is not a decline: {named}"
    );
}
