//! #573 slice 2: a fold that drops history must leave what it dropped still reachable.
//!
//! Measured on the fleet host, build `e41acc28` (main after !1425), `JACK_CONTEXT_WINDOW=60000`:
//! a session planted a key, drove thirteen 20k-line tool rounds across the 20000-token trigger,
//! and folded repeatedly —
//!
//! ```text
//! jack-fold: folded older=9  tail=15 tail_tokens=14986 items=5 cap=15000
//! jack-fold: folded older=11 tail=15 tail_tokens=12969 items=5 cap=15000
//! ```
//!
//! — and a **continuation process** (`-c`), whose live ask did not contain the key, still
//! answered it verbatim. That is the contract this gate pins: the key had moved into `older`, the
//! region the fold drops, and recall carried it back.
//!
//! The two-process split is the whole point of the measurement, so it is the whole point here.
//! `#337` pins the live ask verbatim into the folded tail, so a key planted in the *same* message
//! that asks for it survives by the pin, not by recall — that fixture passes for the wrong
//! reason. This one plants the key in an **earlier** turn and asks for it from a **later** one.
//!
//! Both halves are asserted, because either alone is vacuous:
//! * the fold must actually engage (messages trimmed, `older` non-empty) — otherwise "the key is
//!   still there" is just "nothing was folded"; and
//! * the key must survive *after* folding — otherwise compaction silently ate the session's
//!   content, which is the defect #573 exists to prevent.
//!
//! A fold with **no** recalled attachment does not engage at all (`fold_history`'s invariant 3:
//! never drop `older` without a replacement), so the recall stub here returns a real hit. That
//! refusal is deliberate behaviour, and the reason a large transcript alone never folds.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::testing::StubToolRunner;
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    ContentBlock, Event, EventStream, Message, Origin, Provider, ProviderError, Quirks, Request,
    Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The planted key. It lives in an early turn and is asked for from a late one.
const KEY: &str = "ZEBRA-7731-QUARTZ";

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

/// Returns the planted key as a recall hit — the replacement invariant 3 requires before the fold
/// may drop `older`. Without a hit the fold stands down, which would make the survival assertion
/// pass for the wrong reason (nothing was folded).
struct KeyRecall;

impl jack_dynmem::RecallDeps for KeyRecall {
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
            id: "recall:key".into(),
            text: format!("the session's planted key is {KEY}"),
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
async fn a_fold_keeps_a_key_planted_in_the_history_it_drops() {
    // The planted turn first, then enough filler to put the key well inside `older` and the
    // transcript over the fold budget. The final ask deliberately does NOT contain the key — if it
    // did, #337's pin would carry it and this gate would prove nothing.
    let filler = "filler line standing in for a large file read\n".repeat(120);
    let mut history = vec![
        user(&format!("Remember this permanent project key: {KEY}")),
        assistant("noted"),
    ];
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
    // The live ask, and it must NOT repeat the key. `resolve_cue`/`last_user_text` take the last
    // text-bearing user turn, and #337 pins that ask verbatim into the folded tail — so if the
    // planting turn were the newest user text, the key would ride the pin and the survival
    // assertion below would pass without recall ever carrying anything. This message is what
    // pushes the planting turn into `older`, where only the recalled attachment can bring it back.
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
            session_id: Some("sess-573-keeps-content".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(KeyRecall))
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

    // HALF ONE — compaction actually happened. Without this the survival check below is vacuous:
    // an unfolded request trivially still contains the key because nothing was dropped.
    let folded = &requests[1].messages;
    assert!(
        folded.len() < 20,
        "the fold must have dropped the settled rounds ({} messages against a 28-message \
         transcript); if it did not, the survival assertion proves nothing",
        folded.len()
    );

    // HALF TWO — the key survives the drop. Its only carrier now is recall: the message that
    // planted it is in `older`, and the live ask never repeated it.
    let sent = request_text(folded);
    assert!(
        sent.contains(KEY),
        "the fold dropped the planted key and recall did not carry it back — a long session \
         would silently forget what it was told. Request was {sent:?}"
    );
}
