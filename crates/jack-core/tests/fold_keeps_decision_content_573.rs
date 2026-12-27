//! #573 slice 3: a fold must keep the **decision** tier's content reachable too.
//!
//! Slice 2 ([`fold_keeps_planted_content_573`]) pinned the transcript half: a key planted in the
//! history the fold drops comes back through recall. The supervisor's brief names a second
//! carrier — *"keeping pinned and decision content"* — and the live box cannot settle it:
//!
//! ```text
//! jack-sage-decisions: refresh empty via hybrid in 872 ms; tier now holds 0
//! ```
//!
//! The tier is healthy there; the SAGE store simply holds no decision rows, so a live run proves
//! nothing either way. This gate therefore holds the contract where it is checkable.
//!
//! The distinction that makes this worth its own gate: **decisions are not history**. They are
//! recalled fresh on every request (`recall_for_request_anchored`, virtualize.rs) rather than
//! living in the messages the fold drops, so slice 2's reasoning does not cover them. What must
//! hold is that a fold — which rewrites the message list and re-seats its prefix — still renders
//! the decisions into the request the model receives. A fold that silently dropped the decisions
//! attachment would leave a long session with its own recorded decisions invisible.
//!
//! Both halves are asserted for the same reason as slice 2, because either alone is vacuous:
//! * the fold must actually engage — otherwise "the decision is still there" is just "nothing was
//!   folded"; and
//! * the decision text must be present **after** the fold.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::testing::StubToolRunner;
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    ContentBlock, Event, EventStream, Message, Origin, Provider, ProviderError, Quirks, Request,
    Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The recorded decision. It is never written into the transcript — the only route it can take to
/// the model is the decisions tier, so its presence after a fold is the claim under test.
const DECISION: &str = "DECIDED: the export pipeline migrates to the ledger format before Q3";

/// A window whose fold budget a fixture can reach without a 150k-token file read.
const WINDOW: usize = 20_000;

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

fn text_of(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Every text byte the model is sent, in order — the request as the provider receives it.
fn request_text(messages: &[Message]) -> String {
    messages.iter().map(text_of).collect::<Vec<_>>().join("\n")
}

/// The same ruler the fold measures with (`history_tokens` in `agent.rs`).
fn history_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| jack_context::estimate_tokens(&message.content))
        .sum::<u64>() as usize
}

/// Makes one tool call so the turn has a real round, then answers.
#[derive(Clone)]
struct OneRound {
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl OneRound {
    fn new() -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for OneRound {
    fn name(&self) -> &str {
        "one-round"
    }

    fn quirks(&self) -> Quirks {
        Quirks::VANILLA
    }

    fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(request.clone());
        let events: Vec<Result<Event, ProviderError>> = if n == 0 {
            vec![
                Ok(Event::ToolCallDelta {
                    id: "read-0".into(),
                    name: Some("read_file".into()),
                    arguments_json: r#"{"file_path":"src/notes.rs"}"#.into(),
                }),
                Ok(Event::MessageStop {
                    stop_reason: StopReason::ToolUse,
                }),
            ]
        } else {
            vec![
                Ok(Event::TextDelta {
                    text: "done".into(),
                }),
                Ok(Event::MessageStop {
                    stop_reason: StopReason::EndTurn,
                }),
            ]
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

/// Returns a transcript hit so the fold is allowed to drop `older` — invariant 3 refuses to fold
/// without a replacement, and a fixture that quietly stops folding would make this gate vacuous.
struct FoldReplacement;

impl jack_dynmem::RecallDeps for FoldReplacement {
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
            id: "recall:filler".into(),
            text: "an earlier note about the notes review".into(),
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

/// The decisions tier: contributes the recorded decision and nothing else, exactly as the SAGE
/// adapter contributes tier B.
struct DecisionOnly;

impl jack_dynmem::RecallDeps for DecisionOnly {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<jack_dynmem::RecalledItem> {
        Vec::new()
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<jack_dynmem::RecalledItem> {
        vec![jack_dynmem::RecalledItem {
            id: "decision:export-ledger".into(),
            text: DECISION.into(),
            source: jack_dynmem::RecallSource::Decision,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }]
    }
}

fn read_file_tool() -> ToolDefinition {
    ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

#[tokio::test]
async fn a_fold_keeps_a_decision_the_model_was_told_before_it() {
    // Filler and tool rounds push the transcript over the fold budget. The decision appears in no
    // message, so the only carrier is the decisions tier.
    let filler = "filler line standing in for a large file read\n".repeat(120);
    let mut history = vec![user("Start the notes review."), assistant("starting")];
    for i in 0..12 {
        let id = format!("read-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: serde_json::json!({ "file_path": "src/notes.rs" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: Value::String(filler.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(assistant("all twelve reads are done"));
    history.push(user("Now finish the notes review and report."));

    // Fail-closed: a fixture that no longer reaches the fold is not the shape under test.
    let tokens = history_tokens(&history);
    let limits = jack_dynmem::FoldLimits::for_window(WINDOW);
    assert!(
        tokens > limits.budget,
        "the fixture must be over the fold budget ({tokens} <= {}), or no fold is under test",
        limits.budget
    );

    let provider = OneRound::new();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-573-keeps-decision".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(FoldReplacement))
    .with_decision_tier(Box::new(DecisionOnly))
    .with_tools(
        vec![read_file_tool()],
        Box::new(StubToolRunner::returning("src/notes.rs contents")),
    );

    let result = agent.run(history).await.expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        2,
        "opening request, then the one after the Read"
    );

    // HALF ONE — compaction actually happened. Without this the survival check is vacuous.
    let folded = &requests[1].messages;
    assert!(
        folded.len() < 20,
        "the fold must have dropped the settled rounds ({} messages against a 28-message \
         transcript); if it did not, the survival assertion proves nothing",
        folded.len()
    );

    // HALF TWO — the decision is still rendered into the request the model receives, after the
    // fold rewrote the message list and re-seated its prefix.
    let sent = request_text(folded);
    assert!(
        sent.contains(DECISION),
        "the fold dropped the decisions tier's content — a long session would stop seeing the \
         decisions it recorded. Request was {sent:?}"
    );
}
