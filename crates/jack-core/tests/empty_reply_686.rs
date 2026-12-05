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

use jack_core::{Agent, AgentConfig, EmptyTurn, TurnOutcome, TurnVerdict};
use jack_provider::{
    AnthropicWire, ContentBlock, Message, ProviderError, Role, Transport, WireRequest,
};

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
    let calls = Arc::new(AtomicUsize::new(0));
    let transport = ReplayTransport {
        bodies: Mutex::new(bodies.into_iter().map(String::into_bytes).collect()),
        calls: Arc::clone(&calls),
    };
    let provider = AnthropicWire::with_transport("http://localhost", Box::new(transport));
    let agent = Agent::new(
        Box::new(provider),
        AgentConfig {
            model: "nvidia/Qwen3.8-Flash-Next-NVFP4".into(),
            ..Default::default()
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
const TRIES: usize = 3;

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
        result.verdict("nvidia/Qwen3.8-Flash-Next-NVFP4"),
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
        result.verdict("nvidia/Qwen3.8-Flash-Next-NVFP4"),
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
        .empty_reply_error(Some("nvidia/Qwen3.8-Flash-Next-NVFP4"));
    assert!(
        named.contains("nvidia/Qwen3.8-Flash-Next-NVFP4"),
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
