//! #232: a transport-failure empty that answers a verify steer is RETRIED and the turn finishes —
//! the interactive shape the `!steer` half of #217 used to skip.
//!
//! The reported cell (interactive turn, build already carrying #217; spec lane pid 2606629, rounds
//! 41 and 145): the gate refused, the steer went out, the transport dropped the stream its answer
//! would have arrived on. `transport_failure` was `stop_reason.is_none() && !steer`, so the empty
//! was classified a GENUINE empty, the retry arm below it was skipped, `empty_refusals` was spent,
//! and the turn ended with the retry the trace had just logged never sent.
//!
//! The sibling file `transport_empty_216.rs` owns the same fault when it does NOT answer a steer,
//! and both bound rows on the ladder. This file pins the one extra fact #232 adds to the retry, and
//! it is the one the first draft of this PR got WRONG: because the predicate no longer has a steer
//! term the re-send is the ladder's ordinary retry, and that retry is a **fresh logical call** — the
//! ladder lives in the turn loop (`agent.rs`, the `continue` in the retry arm), which is ABOVE the
//! per-call retry wrapper that owns the #292 `attempt` counter. So the re-send re-enters that
//! wrapper and the tag restarts at **1**: the observed tags are `[1, 1]`, not `[1, 2]`. The attempt
//! tag is therefore *not* what tells the ladder from a restart (both restart it); the tag row pins
//! the fact so a later move of the ladder BELOW the wrapper — which would make it `[1, 2]` — cannot
//! pass silently.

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
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-empty-232\",\"type\":\"message\",\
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
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"chatcmpl-text-232\",\"type\":\"message\",\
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

/// A [`Transport`] that replays a queue of SSE bodies, one per `stream()` call, counts them, and
/// keeps the **attempt tag** (#292) each call was handed.
struct ReplayTransport {
    bodies: Mutex<VecDeque<Vec<u8>>>,
    calls: Arc<AtomicUsize>,
    attempts: Arc<Mutex<Vec<u32>>>,
}

impl Transport for ReplayTransport {
    fn send(&self, request: &WireRequest) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        // Untagged: the loop's own rounds go through `stream_attempt_with`, so this is only the
        // path the adapter would take if it dropped the tag.
        self.record(1, request)
    }

    fn send_with_attempt(
        &self,
        request: &WireRequest,
        attempt: u32,
    ) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        self.record(attempt, request)
    }
}

impl ReplayTransport {
    fn record(
        &self,
        attempt: u32,
        _request: &WireRequest,
    ) -> Result<Box<dyn BufRead + Send>, ProviderError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.attempts.lock().unwrap().push(attempt);
        let body = self.bodies.lock().unwrap().pop_front().unwrap_or_default();
        Ok(Box::new(Cursor::new(body)))
    }
}

/// Build an agent with the verify gate ARMED — the reported configuration — whose transport replays
/// `bodies`, returning the shared call counter and the attempt tags the transport saw, in order.
#[allow(clippy::type_complexity)]
fn agent_over(
    bodies: impl IntoIterator<Item = String>,
) -> (Agent, Arc<AtomicUsize>, Arc<Mutex<Vec<u32>>>) {
    // #621: the empty-transport ladder now spans 110 s (5/15/30/60 s) and these rows walk it to
    // its end. `JACK_RETRY_WAIT_CAP_MS` caps each `retry_sleep_default` wait (#297), so the rows
    // stay millisecond-scale; the schedule itself is pinned by the unit test
    // `the_empty_transport_retry_schedule_spans_about_two_minutes` in `jack-core`.
    std::env::set_var("JACK_RETRY_WAIT_CAP_MS", "1");
    let calls = Arc::new(AtomicUsize::new(0));
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let transport = ReplayTransport {
        bodies: Mutex::new(bodies.into_iter().map(String::into_bytes).collect()),
        calls: Arc::clone(&calls),
        attempts: Arc::clone(&attempts),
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
    (agent, calls, attempts)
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

/// The regression: the steered empty is re-sent and the turn finishes on the retry's answer.
///
/// Three observables, and the middle one is the reason this row exists beside the #216 sibling:
///
/// - the second `stream()` call EXISTS — the retry #232 restores;
/// - the retry is the LADDER's rung (logged `action=retry`), so it is a re-send of the same turn
///   rather than the turn having ended and a new one started — the old `!steer` predicate ended the
///   turn here instead;
/// - the turn finishes clean on the retry's text, so the walk did not end where that classification
///   ended it.
///
/// It also pins the tag shape `[1, 1]`. That is the CORRECT shape, not a defect: the ladder's
/// `continue` is in the turn loop, ABOVE the per-call retry wrapper that owns the #292 counter, so
/// the re-send re-enters the wrapper and `attempt` restarts at 1. The tag is asserted only so a
/// later move of the ladder BELOW the wrapper (which would quietly make it `[1, 2]` and change what
/// the operator's own trace reads) has to come here and say so.
#[tokio::test]
async fn a_steered_transport_empty_is_retried_and_finishes() {
    let (agent, calls, attempts) = agent_over([EMPTY_NOREASON.to_string(), TEXT_TURN.to_string()]);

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
        attempts.lock().unwrap().clone(),
        vec![1, 1],
        "the re-send re-enters the per-call retry wrapper, whose #292 counter starts at 1 for every \
         logical call — the ladder lives in the turn loop above it. A tag of 2 here would mean the \
         ladder moved below the wrapper; the filtered `!steer` predicate would instead have ended \
         the turn with no second call at all"
    );
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the retry answered, so the turn ends cleanly rather than on the steered empty"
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
