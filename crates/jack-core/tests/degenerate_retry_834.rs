//! #834: a degenerate reply must be retried with a **changed** request, and a session must never
//! need a manual compact or a fresh session.
//!
//! The measured incident: a 15,899-message session (~47 MB) whose replies looped, twice. The turn
//! ended. Jack's folding is what keeps a long session working without a human reaching for
//! `/compact`, so the defect is one of **fold quality and retry**, and the retry is the half that
//! matters here: re-asking the request that just looped is the surest way to get the loop again.
//!
//! This gate pins the three things the fix must do, all on the request the retry actually sends:
//!
//! 1. the retry's request is **smaller** than the one that looped (the fold tightened), and
//! 2. the repeated tool output in the live tail is **de-duplicated**, so the bulk is not re-sent
//!    at all, and
//! 3. the retry **succeeds** — its second reply is presented as the turn's answer.
//!
//! The stub provider is the loop: it classifies the reply it was asked to give, so the first call
//! emits a repetition loop and every later call answers normally. That makes "the retry was spent"
//! a fact of the fixture rather than of the model.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    CallOptions, ContentBlock, Event, EventStream, Message, Origin, Provider, ProviderError,
    Quirks, Request, Role, StopReason,
};
use serde_json::Value;

/// The session's language, so the language class cannot fire on the fixtures.
const ANSWER: &str = "ANSWER-SENTINEL-834";

/// A sentence repeated past `REPETITION_MIN_REPEATS` and over `REPETITION_MIN_TOTAL_CHARS`, so the
/// reply classifies as a repetition loop and is discarded.
fn looping_reply() -> String {
    let sentence = "the same sentence over and over carries no answer";
    format!("{sentence}. ").repeat(8) + sentence
}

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

fn assistant_tool_use(id: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: id.into(),
            name: "read_file".into(),
            input: serde_json::json!({ "file_path": "src/huge.rs" }),
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn tool_result(id: &str, payload: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: Value::String(payload.into()),
            tool_use_result: None,
            is_error: false,
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// The same ruler the fold measures with, and what the assertion compares: the retry must send
/// FEWER of these than the request that looped.
fn history_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| jack_context::estimate_tokens(&message.content))
        .sum::<u64>() as usize
}

/// A provider that loops on its first call and answers on every later one, recording each request
/// and the sampling it was asked for.
#[derive(Clone)]
struct LoopThenAnswer {
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Request>>>,
    options: Arc<Mutex<Vec<CallOptions>>>,
}

impl LoopThenAnswer {
    fn new() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            requests: Arc::new(Mutex::new(Vec::new())),
            options: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

impl Provider for LoopThenAnswer {
    fn name(&self) -> &str {
        "loop-then-answer"
    }

    fn quirks(&self) -> Quirks {
        Quirks::VANILLA
    }

    fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        self.stream_attempt_with(request, 1, CallOptions::NONE)
    }

    /// Overridden because the sampling the retry changes rides [`CallOptions`], not the request —
    /// a stub that only implements `stream` cannot witness half the fix.
    fn stream_attempt_with(
        &self,
        request: Request,
        _attempt: u32,
        options: CallOptions,
    ) -> Result<EventStream, ProviderError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request);
        self.options.lock().unwrap().push(options);
        let text = if n == 0 {
            looping_reply()
        } else {
            ANSWER.to_string()
        };
        let events: Vec<Result<Event, ProviderError>> = vec![
            Ok(Event::TextDelta { text }),
            Ok(Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            }),
        ];
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

/// Stands in for the recall side: the fold needs an attachment to put where the folded history was.
struct OneHitRecall;

impl jack_dynmem::RecallDeps for OneHitRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<jack_dynmem::RecalledItem> {
        vec![jack_dynmem::RecalledItem {
            id: "recall:1".into(),
            text: "an older recalled note".into(),
            source: jack_dynmem::RecallSource::Transcript,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }]
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<jack_dynmem::RecalledItem> {
        Vec::new()
    }
}

/// A long session whose tail repeats: the same tool output re-read over and over, the measured
/// shape of the incident's tail. Twenty-four rounds is deliberate — the fold protects the newest
/// few rounds as a working set, so a fixture of two or three rounds has every duplicate inside that
/// window and nothing to release. A repeat loop is a defect of long sessions, and so is this gate.
//
// Sized so the FIRST request is under the fold budget (~56k tokens against a 100k budget on this
// 200k window): the loop must be answered from an UNFOLDED request, because that is the shape the
// incident had and the one the retry has to improve on. A fixture already folded on its first
// request would compare two folds and could not tell the retry's tightening from the first fold.
const ROUNDS: usize = 24;
const BIG: usize = 150;

/// One round's payload, and how many of them a request carries — the de-duplication observable.
fn payload() -> String {
    "line of a large file that the model read again and again\n".repeat(BIG)
}

fn big_tool_results(messages: &[Message]) -> usize {
    messages
        .iter()
        .filter(|message| {
            message.content.iter().any(|block| {
                matches!(block, ContentBlock::ToolResult { content, .. }
                    if content.as_str().is_some_and(|text| text.len() > BIG * 10))
            })
        })
        .count()
}

fn repeating_session() -> Vec<Message> {
    let payload = payload();
    let mut history = vec![
        user("map the export path and report the totals"),
        assistant("on it"),
    ];
    for round in 0..ROUNDS {
        let id = format!("read-{round}");
        history.push(assistant_tool_use(&id));
        history.push(tool_result(&id, &payload));
        history.push(assistant("still reading"));
    }
    // The live brief the turn answers, idle arrival.
    history.push(user("now report the totals"));
    history
}

#[tokio::test]
async fn a_degenerate_reply_is_retried_with_a_smaller_deduped_request() {
    let history = repeating_session();
    let provider = LoopThenAnswer::new();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-834-loop".into()),
            context_window: Some(200_000),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall));

    let result = agent.run(history).await.expect("the turn completes");

    // (3) The retry recovered, so the operator never hears about a compact or a new session.
    assert_eq!(
        result.outcome,
        TurnOutcome::EndTurn,
        "the retry answered, so the turn ends normally"
    );
    let answer = result
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .expect("the retry's answer is in the transcript");
    assert!(
        matches!(&answer.content[0], ContentBlock::Text { text } if text == ANSWER),
        "the presented answer is the RETRY's, not the discarded loop: {:?}",
        answer.content
    );

    let requests = provider.requests.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        2,
        "exactly one retry: the first reply looped, the second answered"
    );

    // (1) The retry CHANGED its input — a smaller request, which is the whole point.
    let looped = history_tokens(&requests[0].messages);
    let retried = history_tokens(&requests[1].messages);
    assert!(
        retried < looped,
        "the retry must send a smaller request than the one that looped \
         (retried {retried} >= looped {looped})"
    );

    // (2) The repeated tool output is de-duplicated: fewer copies ride the retry than rode the
    // request that looped. Counting the payload rather than comparing totals keeps this honest
    // about WHICH half of the change did the work — a smaller request alone could be all trim.
    let before = big_tool_results(&requests[0].messages);
    let after = big_tool_results(&requests[1].messages);
    assert!(
        after < before,
        "the repeated tool output must be de-duplicated, but the retry carries as many copies as \
         the request that looped ({after} >= {before})"
    );

    // The sampling half: the retry is hotter, and the session's setting is untouched.
    let options = provider.options.lock().unwrap().clone();
    assert_eq!(
        options[1].temperature_tenths,
        Some(jack_core::token_ledger::RETRY_TEMPERATURE_TENTHS),
        "the retry must sample off the loop, not re-roll the same temperature"
    );
    assert_eq!(
        options[0].temperature_tenths, None,
        "an ordinary call still states no temperature"
    );
}

/// The tightened shape must not leak past the retry: the step after it is shaped like any other.
#[tokio::test]
async fn the_tightening_does_not_outlive_the_retry() {
    let provider = LoopThenAnswer::new();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-834-reset".into()),
            context_window: Some(200_000),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall));

    // Two turns on the same agent: the first spends the retry, the second must be ordinary.
    agent.run(repeating_session()).await.expect("first turn");
    provider.calls.store(1, Ordering::SeqCst);
    agent
        .run(vec![user("and the next question")])
        .await
        .expect("second turn");

    let options = provider.options.lock().unwrap().clone();
    let after = options.last().expect("the second turn called the model");
    assert_eq!(
        after.temperature_tenths, None,
        "the retry's temperature belonged to that one call, not the rest of the run"
    );
}
