//! #303 S4 acceptance (note 15730), driven through the **real** agent loop and the real `--debug`
//! sink.
//!
//! The unit rows prove the seam order; this row proves the **witness**: the lines an operator (or a
//! reviewer) can grep in `--debug` must actually print when a tool batch is followed by an
//! associative recall, when that memo is appended, and when a tail overflow re-runs fold recall.
//! Separate test binary, so the process-wide first-install sink belongs to this test alone.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_dynmem::{RecallDeps, RecallSource, RecalledItem};
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
use serde_json::json;

const REQUEST: &str = "the release bundle gate rejects our archive every time; work out why";

/// One tool result big enough to put the history over the fold budget and to make the next
/// request's verbatim tail overflow its token cap. `NEWFILE` sits in the last 800 chars, so it is
/// the mid-turn cue.
fn big_result() -> String {
    format!(
        "{}\nNEWFILE src/gate/archive.rs — the header check rejects the bundle",
        "x".repeat(80_000)
    )
}

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
    }
}

fn tool_turn(id: &str) -> Vec<Event> {
    vec![
        Event::ToolCallDelta {
            id: id.into(),
            name: Some("read_file".into()),
            arguments_json: "{}".into(),
        },
        Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        },
    ]
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

fn read_file_tool() -> ToolDefinition {
    ToolDefinition {
        name: "read_file".into(),
        description: "Read a file".into(),
        input_schema: json!({ "type": "object" }),
    }
}

/// Answers every query with four items and records the cue.
struct CountingRecall {
    queries: Arc<Mutex<Vec<String>>>,
}

impl RecallDeps for CountingRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        query_text: &str,
        _k: usize,
    ) -> Vec<RecalledItem> {
        self.queries.lock().unwrap().push(query_text.to_string());
        (0..4)
            .map(|i| RecalledItem {
                id: format!("r{i}"),
                text: format!("RECALLED ITEM {i}"),
                source: RecallSource::Transcript,
                links: Vec::new(),
            })
            .collect()
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<RecalledItem> {
        Vec::new()
    }
}

fn message_text(message: &Message) -> String {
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

fn has_tool_result(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|block| matches!(block, ContentBlock::ToolResult { .. }))
}

#[tokio::test]
async fn the_debug_trace_witnesses_one_mid_turn_recall_and_the_refold() {
    struct FileSink(std::path::PathBuf);
    impl jack_provider::debug::DebugSink for FileSink {
        fn log(&self, message: &str) {
            use std::io::Write as _;
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&self.0)
            {
                let _ = file.write_all(format!("{message}\n").as_bytes());
            }
        }
    }
    let path = std::env::temp_dir().join(format!("jack-303-s4-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&path);
    assert!(
        jack_provider::debug::install(Arc::new(FileSink(path.clone()))),
        "this binary's first install owns the process-wide sink"
    );

    // Enough tool rounds that `split_tail_safe` leaves messages in `older` and the fold actually
    // stores a prefix (with fewer than 16 messages every fold refuses, and no re-fold is possible).
    const ROUNDS: usize = 12;
    let mut stub = StubProvider::new(Quirks::VANILLA);
    for round in 0..ROUNDS {
        stub = stub.with_script(tool_turn(&format!("c{round}")));
    }
    let provider = SharedStub::new(stub.with_script(text_turn("the header check is the cause")));
    let queries = Arc::new(Mutex::new(Vec::new()));
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(20),
            session_id: Some("sess-303-s4".into()),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool()],
        Box::new(StubToolRunner::returning(big_result())),
    )
    .with_dynmem(Box::new(CountingRecall {
        queries: queries.clone(),
    }));

    let result = agent.run(vec![user(REQUEST)]).await.unwrap();
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    // Item 1, at the transcript seam: exactly one associative recall in the turn, ≤4 items, and the
    // memo sits after the tool result.
    let newfile_queries = queries
        .lock()
        .unwrap()
        .iter()
        .filter(|query| query.contains("NEWFILE"))
        .count();
    assert_eq!(
        newfile_queries, 1,
        "the tool batch must fire exactly one associative recall"
    );

    let requests = provider.requests();
    // #201 read side: the memo also rides the turn's FIRST request — with no tool batch yet the
    // live ask is the fallback cue, so the first memo-bearing request is preceded by the user turn,
    // not by a tool result. Select the first request where the memo follows a tool result: that is
    // the seam this row witnesses.
    let memo_request = requests
        .iter()
        .find(|request| {
            let messages = &request.messages;
            messages
                .last()
                .is_some_and(|message| message_text(message).contains("<mid-turn-recall>"))
                && messages.len() >= 2
                && has_tool_result(&messages[messages.len() - 2])
        })
        .expect(
            "no request shaped [.., tool-result, <mid-turn-recall>]: the memo is appended nowhere \
             after a tool batch",
        );
    let memo = memo_request.messages.last().unwrap();
    let memo_text = message_text(memo);
    assert!(
        memo_text.contains("trusted continuity"),
        "the memo carries the trusted-continuity header: {memo_text}"
    );
    assert!(
        memo_text
            .lines()
            .filter(|line| line.starts_with("- "))
            .count()
            <= 4,
        "the memo carries at most 4 items"
    );
    assert!(
        has_tool_result(&memo_request.messages[memo_request.messages.len() - 2]),
        "the memo is appended after the tool results"
    );

    // Universal arm: wherever a request carries both a tool result and the memo, the memo must sit
    // AFTER the last tool result. The existential arm above still finds a good request if a later
    // one inverts the order, so this arm is what reds on an inversion anywhere in the transcript.
    for request in &requests {
        let messages = &request.messages;
        let memo_at = messages
            .iter()
            .position(|message| message_text(message).contains("<mid-turn-recall>"));
        let tool_at = messages.iter().rposition(has_tool_result);
        if let (Some(memo_at), Some(tool_at)) = (memo_at, tool_at) {
            assert!(
                memo_at > tool_at,
                "request {memo_at}/{tool_at}: the mid-turn memo sits before a tool result"
            );
        }
    }

    // The `--debug` witness lines are on disk, not inferred from a green exit.
    let logged = std::fs::read_to_string(&path).expect("the debug log is on disk");
    for line in [
        "jack-midturn: built",
        "jack-midturn: appended",
        "jack-fold: re-recall",
    ] {
        assert!(
            logged.contains(line),
            "the --debug trace must print {line:?}: {logged}"
        );
    }
}
