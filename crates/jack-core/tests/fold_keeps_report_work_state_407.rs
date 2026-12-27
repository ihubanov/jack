//! #407: a fold must not drop the subagent report that holds the turn's work state.
//!
//! Replayed from the fleet measurement of the spec lane (session 9917b257, 2026-12-20): the lane
//! was told a subagent had finished step 6, then worked for ~50 minutes across repeated folds.
//! By the time it went looking for what it had already established, the subagent's report — the
//! four proofs (a)-(d) and the staged commit — was 450 transcript messages behind the fold window,
//! the fresh brief pointed back at it ("as I decided earlier"), and the lane re-derived the state
//! from the raw transcript instead of having it in hand.
//!
//! The contract this gate pins: a background report that carried the turn's work state must still
//! be reachable after the fold that evicts the message it arrived in — either pinned, or carried
//! forward in the fold summary. The report is a harness meta turn (`is_meta: true`), so it is
//! never the live ask, never a pin, and never an assistant finding: nothing today carries it back.
//!
//! Both halves are asserted, for the same reason as the #573 gates: either alone is vacuous.
//! * the fold must actually engage — else "the state is still there" is just "nothing was folded";
//! * the state must be present **in the request the model receives after** that fold.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use jack_core::testing::StubToolRunner;
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    ContentBlock, Event, EventStream, Message, Origin, Provider, ProviderError, Quirks, Request,
    Role, StopReason, ToolDefinition,
};
use serde_json::Value;

/// The work state the subagent's report carried. It lives only in that report message: the live
/// ask never repeats it, and the recall stub below deliberately does not return it.
const WORK_STATE: &str =
    "PROOFS-A-D-COMPLETE staged-commit-token=QZ-407-STAGED workflow-edit-pending";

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

/// A background report as the lead receives it (`Agent::fold_background_reports`): a harness meta
/// user turn carrying the rendered report **and** the typed `Reported` record the fold attaches
/// beside it (#328, #697), never the user's own words.
fn report(state: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![
            ContentBlock::Text {
                text: format!(
                    "[background subagent spawn-6 (\"#380 step 6 corpus\") completed]\n{state}"
                ),
            },
            ContentBlock::Event(jack_provider::TranscriptEvent::Reported {
                id: "spawn-6".into(),
                block_index: Some(0),
            }),
        ],
        // Harness feedback, not the user's words: never a cue and never a pin (#228).
        is_meta: true,
        origin: Origin::Legacy,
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

/// Returns an unrelated recall hit — the replacement invariant 3 requires before the fold may drop
/// `older`. The hit is deliberately NOT the work state: the state's only carrier is the report
/// message itself, so if it survives, the fold (or a pin) is what carried it, not this stub.
struct UnrelatedRecall;

impl jack_dynmem::RecallDeps for UnrelatedRecall {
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
            id: "recall:unrelated".into(),
            text: "an unrelated earlier note about the build cache".into(),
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
async fn a_fold_keeps_the_work_state_a_subagent_report_carried() {
    // The report arrives, the lead acknowledges, then enough work pushes the report message deep
    // into `older`. The final ask deliberately does NOT repeat the state — if it did, #337's pin
    // would carry it and this gate would prove nothing.
    let filler = "filler line standing in for a large file read\n".repeat(120);
    let mut history = vec![
        user("continue the #380 step 6 corpus work"),
        assistant("Spawned the subagent for step 6; it will report."),
        // The background report lands here, as a harness meta turn.
        report(WORK_STATE),
        assistant("Report noted — the proofs are in and the commit is staged."),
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
    // The live ask, and it must NOT repeat the work state: #337 pins the last text-bearing user
    // turn verbatim into the folded tail, so repeating it here would prove nothing.
    history.push(user("Now finish the corpus job and report."));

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
            session_id: Some("sess-407-report-state".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(UnrelatedRecall))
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

    // HALF ONE — compaction actually happened. Without this the survival check below is vacuous.
    let folded = &requests[1].messages;
    assert!(
        folded.len() < 20,
        "the fold must have dropped the settled rounds ({} messages against a 30-message \
         transcript); if it did not, the survival assertion proves nothing",
        folded.len()
    );

    // HALF TWO — the work state survives the drop. Its only carrier was the report message, which
    // the fold put in `older`; nothing in the request repeats it, and the recall stub does not
    // return it. If it is not here, the lane has to re-derive its own state from the transcript.
    let sent = request_text(folded);
    assert!(
        sent.contains(WORK_STATE),
        "the fold dropped the subagent report that held the work state, and nothing took it \
         forward (pinned, or in the fold summary). Request was {sent:?}"
    );
}
