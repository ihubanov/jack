//! #434: the live brief must still be the live instruction after the turn's first tool round.
//!
//! Measured on J1, build `a65e122c`, 2026-11-02 05:31Z (session
//! `36588063-605a-4e44-b0a0-737023a05f9e`, debug sink `~/.jack/debug/jack-1062582.txt`):
//!
//! * The new brief arrived and the turn's **opening** request seated it:
//!   `jack-fold: #416 ask-reseated … blocks_above=249`, then
//!   `request final_user chars=370 … preview="Supervisor: !1059 p8197 publish-voice red…"`.
//! * The model read one file (its only tool round).
//! * On the very next request the debug line read
//!   `jack-fold: synthetic-lifted … blocks=1 anchor=1` and
//!   `request final_user chars=0 user_blocks=127 messages=252 preview=""` — the request's
//!   final user-role text block was **empty**, because it was the tool result, while the live
//!   brief sat at the head (`anchor=1`, #337).
//! * The lane answered the **previous** task: "Confirmed the pushed state … Stopping here per
//!   instruction; I'm not watching 8197."
//!
//! The opening request is re-seated (#416), but every later request of the turn is not. This is
//! the issue's acceptance: a session past the fold threshold must answer an unrelated brief B,
//! not carry task A's state as the live instruction.
//!
//! An answer is nondeterministic, so this gate pins the **deterministic** thing a model reads:
//! the request's final user-role text block. The provider is a scripted oracle — it never sees
//! anything but that block. On the opening request it makes one `Read` call (so the turn
//! continues); on the next request it answers B if the final user text carries B's sentinel and
//! A otherwise. That makes "the answer is about B" a stable function of the assembled request:
//! the exact seam the measured `request final_user chars=0` line reports.
//!
//! **Was RED, now green** — the second request's final user block used to be empty, so the oracle
//! answered A. The fix re-seats the live ask last on every request of the turn
//! (`reseat_live_ask`, `crates/jack-core/src/agent.rs`), so the gate is no longer `#[ignore]`d and
//! runs in the required CI job.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::testing::StubToolRunner;
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    ContentBlock, Event, EventStream, Message, Origin, Provider, ProviderError, Quirks, Request,
    Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The issue's measured threshold: past 150k tokens. The fold engages at half the model's
/// context window, so the shipped 200k window trips at 100k — a >150k session is well past it.
const WINDOW: usize = 200_000;
const OVER_THRESHOLD: usize = 150_000;

/// Task A (the previous turn) and task B (the unrelated new brief). Each carries one sentinel
/// that must never be mistaken for the other.
const A_SENTINEL: &str = "A-SENTINEL-198";
const B_SENTINEL: &str = "B-SENTINEL-542";
const A_ANSWER: &str = "ANSWER-A-SENTINEL-198";
const B_ANSWER: &str = "ANSWER-B-SENTINEL-542";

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

/// The final **user-role** text block, joined exactly as the #416 `request final_user` line reads
/// it. An empty string is the measured failure: the newest user-role message is a tool result.
fn final_user_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.role == Role::User)
        .map(text_of)
        .unwrap_or_default()
}

/// The same ruler the fold measures with (`history_tokens` in `agent.rs`).
fn history_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| jack_context::estimate_tokens(&message.content))
        .sum::<u64>() as usize
}

/// A provider that can only answer from the request's final user-role text block.
///
/// The first call is the turn's opening request: it emits one `Read` call so a real tool round
/// runs (the measured "the lane read one file"). Every later call answers from the wire alone.
#[derive(Clone)]
struct BriefOracle {
    calls: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl BriefOracle {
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

impl Provider for BriefOracle {
    fn name(&self) -> &str {
        "brief-oracle"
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
                    id: "read-b".into(),
                    name: Some("read_file".into()),
                    arguments_json: r#"{"file_path":"src/brief_b.rs"}"#.into(),
                }),
                Ok(Event::MessageStop {
                    stop_reason: StopReason::ToolUse,
                }),
            ]
        } else {
            let live = final_user_text(&request.messages);
            let answer = if live.contains(B_SENTINEL) {
                B_ANSWER
            } else {
                A_ANSWER
            };
            vec![
                Ok(Event::TextDelta {
                    text: answer.into(),
                }),
                Ok(Event::MessageStop {
                    stop_reason: StopReason::EndTurn,
                }),
            ]
        };
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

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
            text: "an older recalled note from task A".into(),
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

fn read_file_tool() -> ToolDefinition {
    ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        input_schema: serde_json::json!({ "type": "object" }),
    }
}

#[tokio::test]
async fn a_new_brief_is_the_live_instruction_after_the_turn_first_tool_round() {
    // Task A's previous turn, then a long tool tail, then the unrelated brief B — the shape of
    // the 05:31Z session. The filler is sized so the transcript is genuinely past the issue's
    // 150k-token threshold, not merely past a fixture's cap.
    let filler = "filler line that stands in for a large file read\n".repeat(750);
    let mut history = vec![
        user(&format!(
            "{A_SENTINEL}: map the export path, verify the totals, and post the summary"
        )),
        assistant("on it"),
    ];
    for i in 0..20 {
        let id = format!("read-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: serde_json::json!({ "file_path": "src/export_a.rs" }),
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
    history.push(assistant(&format!("{A_ANSWER}: totals verified, pushed")));
    // The unrelated new brief, idle arrival: a plain user message.
    history.push(user(&format!(
        "{B_SENTINEL}: rotate the staging keys and post the diff"
    )));

    // Fail-closed: a fixture that no longer reaches the fold is not the shape under test.
    let tokens = history_tokens(&history);
    let limits = jack_dynmem::FoldLimits::for_window(WINDOW);
    assert!(
        tokens > OVER_THRESHOLD,
        "the session must be past the issue's 150k threshold ({tokens} <= {OVER_THRESHOLD})"
    );
    assert!(
        tokens > limits.budget,
        "the session must be over the fold budget ({tokens} <= {})",
        limits.budget
    );

    let provider = BriefOracle::new();
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-434-live".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall))
    .with_tools(
        vec![read_file_tool()],
        Box::new(StubToolRunner::returning("B's file contents")),
    );

    let result = agent.run(history).await.expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        2,
        "the turn must be two requests: its opening one, then the one after its Read round"
    );

    // The opening request is NOT the defect: it seats B last (#416). Asserting it keeps the gate
    // honest about where the failure lives and proves the fold ran at the turn boundary.
    let opening_final = final_user_text(&requests[0].messages);
    assert!(
        opening_final.contains(B_SENTINEL),
        "the turn's opening request must end on the new brief; got {opening_final:?}"
    );
    assert!(
        requests[1].messages.len() < 44,
        "the fold must have trimmed the second request ({} messages against a 44-message \
         transcript), or this fixture is not the measured shape",
        requests[1].messages.len()
    );

    // THE CONTRACT. On the request that follows the turn's first tool round, the newest user
    // text must still be the live brief — not an empty tool result, and never task A's state.
    let live = final_user_text(&requests[1].messages);
    assert!(
        !live.trim().is_empty(),
        "RED today: `request final_user chars=0` — the request's final user block is the tool \
         result, so the model has no live instruction and answers the previous task"
    );
    assert!(
        live.contains(B_SENTINEL),
        "the final user block must carry the new brief B; got {live:?}"
    );
    assert!(
        !live.contains(A_SENTINEL),
        "task A's state must never be the live instruction; got {live:?}"
    );

    // The answer the oracle produced from that block is about B.
    let reply = result
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .map(text_of)
        .expect("the turn produced an assistant reply");
    assert_eq!(
        reply, B_ANSWER,
        "the lane answered the previous task instead of the new brief: it read no live \
         instruction off the wire"
    );
}
