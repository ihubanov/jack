//! #303 S4 acceptance (note 15730), driven through the **real** agent loop and the real `--debug`
//! sink.
//!
//! The unit rows prove the seam order; this row proves the **witness**: the lines an operator (or a
//! reviewer) can grep in `--debug` must actually print when a tool batch is followed by an
//! associative recall, when that memo is appended, and when a tail overflow re-runs fold recall.
//! Separate test binary, so the process-wide first-install sink belongs to this test alone.

use std::sync::{Arc, Mutex};

use jack_core::poll_nudge::PollNudgeSettings;
use jack_core::repeat_nudge::RepeatNudgeSettings;
use jack_core::testing::{SharedStub, StubProvider, StubToolRunner};
use jack_core::{Agent, AgentConfig, ToolOutput, ToolRunner, TurnOutcome};
use jack_dynmem::{RecallDeps, RecallSource, RecalledItem};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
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
        origin: Origin::Operator,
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

/// Answers every query with four items and records the cue. Item ids are unique per query (see
/// `search_transcript`): the turn-start cue and the tool-batch cue must return **different** items,
/// or #324's once-per-turn dedupe suppresses the tool-batch append and this seam has no witness.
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
        // #324: unique ids per query. Returning the same ids for every cue would make the
        // tool-batch append an `already-cued` no-op, so this double would stop witnessing the
        // seam it is here to watch (#324's own unit test supplies repeated ids on purpose).
        let query = {
            let mut queries = self.queries.lock().unwrap();
            queries.push(query_text.to_string());
            queries.len()
        };
        (0..4)
            .map(|i| RecalledItem {
                id: format!("r{query}-{i}"),
                text: format!("RECALLED ITEM {query}.{i}"),
                source: RecallSource::Transcript,
                is_prompt: false,
                provenance: jack_dynmem::RecallProvenance::default(),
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
            // #385: pin the model's window so this fixture keeps its original 16k budget / 8k cap.
            context_window: Some(32_000),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool()],
        Box::new(StubToolRunner::returning(big_result())),
    )
    .with_dynmem(Box::new(CountingRecall {
        queries: queries.clone(),
    }))
    // #76 promoted `JACK_REPEAT_NUDGE`. The arm APPENDS `identical to call N with nothing changed
    // since; its result was …` to a repeated call's RESULT, and that text is this fixture's cue — so
    // an identical repeat stops sharing a cue key and fires its own recall (3 recalls instead of the
    // 1 and 2 asserted below). Declined here: the rows are about the cue key, not the note.
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    // `JACK_POLL_NUDGE` was promoted by the same flip and appends the poll-loop guidance
    // (`WatchOutput`, `run_in_background`) to the FIRST big result — the same cue-shaped problem:
    // BASE came back annotated, so the arm's own layout/word-split rows stopped matching it.
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(vec![user(REQUEST)]).await.unwrap();
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    // Item 1, at the transcript seam: exactly one associative recall in the turn, ≤4 items, and
    // (#431) the memo is appended at the tail, after the newest user content.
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
    // #201 read side / #434 (note 23337): the memo also rides the turn's FIRST request, and it is
    // never the request's final user text — the live ask is. Select the first request that carries
    // both a tool result and the memo: that is the seam this row witnesses.
    let memo_request = requests
        .iter()
        .find(|request| {
            let messages = &request.messages;
            messages
                .iter()
                .any(|message| message_text(message).contains("<mid-turn-recall>"))
                && messages.iter().any(has_tool_result)
        })
        .expect(
            "no request shaped [.., tool-result + <mid-turn-recall>]: the memo is appended \
             nowhere after a tool batch",
        );
    let memo_at = memo_request
        .messages
        .iter()
        .position(|message| message_text(message).contains("<mid-turn-recall>"))
        .expect("the selected request carries the memo");
    let memo = &memo_request.messages[memo_at];
    let memo_text = message_text(memo);
    assert!(
        memo_text.contains("retrieved from a memory store"),
        "the memo carries the recalled-memory frame: {memo_text}"
    );
    // Non-vacuity: the memo found above must be the **tool-batch cue's** answer, not a start-of-turn
    // memo riding a later request. Without this arm a future dedupe change could re-append the
    // turn-start items after a tool result and the existential find would go green while the
    // tool-batch seam was dead. The double's item text names the cue ordinal, so the memo itself
    // says which cue produced it.
    let tool_batch = {
        let queries = queries.lock().unwrap();
        queries
            .iter()
            .position(|query| query.contains("NEWFILE"))
            .expect("the tool-batch cue is asked")
    };
    let memo_cues: Vec<usize> = memo_text
        .split("RECALLED ITEM ")
        .skip(1)
        .filter_map(|rest| rest.split('.').next()?.parse::<usize>().ok())
        .collect();
    assert!(
        !memo_cues.is_empty(),
        "the seam memo is non-empty and carries the double's items: {memo_text}"
    );
    assert!(
        memo_cues.iter().all(|cue| *cue == tool_batch + 1),
        "the seam memo is the tool-batch cue's answer (cue {}), not another cue's: {memo_text}",
        tool_batch + 1
    );
    assert!(
        memo_text
            .lines()
            .filter(|line| line.starts_with("- "))
            .count()
            <= 4,
        "the memo carries at most 4 items"
    );
    // #431: the memo is appended at the TAIL, after the newest user content — never lifted above
    // the tool round. #465: it may NOT be the request's final message either — the newest
    // user-role text the model reads must be the operator's ask, re-shown behind the #470
    // already-delivered frame when this request did not fold.
    let newest_tool = memo_request
        .messages
        .iter()
        .rposition(has_tool_result)
        .expect("the selected request carries a tool result");
    assert!(
        newest_tool < memo_at,
        "the memo is appended AFTER the newest tool result (tool at {newest_tool}, memo at \
         {memo_at})"
    );
    // #465: the ask — not the memo — is the final user-role text on the request.
    // #496: the #470 already-delivered frame rides directly above the ask. TWO shapes are correct
    // and this assertion tolerates both, because they belong to different `reseat_live_ask` arms:
    //   * the FOLDED arm (this fixture's shape) pushes the frame as its own `is_meta` message and
    //     then the bare ask — untouched by #496;
    //   * the UNFOLDED mid-turn arm pushes ONE merged message (frame block first, verbatim ask
    //     last), so a round relocates exactly one message and `prefix_cache_661`'s one-message
    //     floor holds.
    // What is asserted is the order and the text: the ask is the request's final user-role text,
    // and the frame sits immediately above it — never below, never separated.
    let last = memo_request
        .messages
        .last()
        .expect("the selected request is never empty");
    assert!(
        last.role == Role::User && !last.is_meta,
        "#465: the final message is the ask, not a harness block: {last:?}"
    );
    let blocks: Vec<&str> = last
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(
        blocks.last().copied(),
        Some(REQUEST),
        "#465: the final user-role text on the request is the operator's ask: {last:?}"
    );
    let frame_above = if blocks.len() == 1 {
        // The folded arm: the frame is the message directly above the ask.
        let above = &memo_request.messages[memo_request.messages.len() - 2];
        assert!(
            above.is_meta && message_text(above).starts_with("[harness]"),
            "the #470 already-delivered frame rides directly above the ask: {above:?}"
        );
        above
    } else {
        // The #496 unfolded arm: the frame and the ask are ONE message, frame block first.
        assert!(
            blocks[0].starts_with("[harness]"),
            "the #470 already-delivered frame rides directly above the ask, in block order: {last:?}"
        );
        &memo_request.messages[memo_request.messages.len() - 1]
    };
    assert!(
        message_text(frame_above).starts_with("[harness]")
            && message_text(frame_above).contains("re-seated by the harness"),
        "the frame above the ask is the #470 already-delivered frame: {frame_above:?}"
    );
    assert!(
        memo_at < memo_request.messages.len() - 1,
        "#465: the mid-turn memo may not own the request's tail"
    );

    // Universal arm: wherever a request carries both a tool result and the memo, the memo must sit
    // AFTER the last tool result — the synthesized run is appended at the tail, never spliced back
    // above the history (#431) — and the request must still END on the live ask (#465).
    for request in &requests {
        let messages = &request.messages;
        let memo_at = messages
            .iter()
            .position(|message| message_text(message).contains("<mid-turn-recall>"));
        let tool_at = messages.iter().rposition(has_tool_result);
        if let (Some(memo_at), Some(tool_at)) = (memo_at, tool_at) {
            assert!(
                tool_at < memo_at,
                "request {memo_at}/{tool_at}: the mid-turn memo sits before a tool result"
            );
            assert_ne!(
                memo_at,
                messages.len() - 1,
                "#465: the mid-turn memo is never the newest user-role text"
            );
            let last = messages.last().expect("a request is never empty");
            assert!(
                last.role == Role::User && !last.is_meta,
                "#465: request ends on the live ask, not on a harness row: {last:?}"
            );
            let texts: Vec<&str> = last
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                texts.last().copied(),
                Some(REQUEST),
                "#465: request's final user-role text is the operator's ask"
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

/// The old order-insensitive key, reproduced only to prove the two cues below are a pure
/// reordering under it. If this equality ever fails, the test stops witnessing the defect.
fn word_set(text: &str) -> Vec<String> {
    let mut words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 3)
        .map(|word| word.to_lowercase())
        .collect();
    words.sort();
    words.dedup();
    words
}

/// A tool runner that returns a different result per call (the stub runner returns one for all).
struct PerCallRunner {
    outputs: Vec<String>,
    next: Mutex<usize>,
}

#[async_trait::async_trait]
impl ToolRunner for PerCallRunner {
    async fn run(&self, _call_id: &str, _tool: &str, _input: &serde_json::Value) -> ToolOutput {
        let mut next = self.next.lock().unwrap();
        let index = (*next).min(self.outputs.len() - 1);
        *next += 1;
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: self.outputs[index].clone(),
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

/// #201 P3 (note 16164 finding 2): the material-change key is whitespace-only, so a cue that only
/// **reorders** the same words is a real change and fires its own recall.
///
/// Reds on the order-insensitive key this replaced: the second cue has the same word multiset, so
/// the old key suppressed the delta and the run issued exactly one `NEWFILE` query. The run itself
/// is the real agent loop; only the tools and the recall store are doubles.
#[tokio::test]
async fn a_reordered_cue_fires_its_own_mid_turn_recall() {
    // Same word multiset, different order — and both carry `NEWFILE`, the token the assertion
    // counts. A pure reorder is what the old key collapsed; the guard below keeps that true.
    const FIRST: &str = "the archive gate rejects the bundle NEWFILE alpha";
    const SECOND: &str = "alpha NEWFILE bundle the rejects gate archive the";
    assert_ne!(FIRST, SECOND);
    assert_eq!(
        word_set(FIRST),
        word_set(SECOND),
        "the two cues must be a pure reordering, or this test stops witnessing the defect"
    );

    let mut stub = StubProvider::new(Quirks::VANILLA);
    stub = stub.with_script(tool_turn("c0"));
    stub = stub.with_script(tool_turn("c1"));
    let provider = SharedStub::new(stub.with_script(text_turn("done")));
    let queries = Arc::new(Mutex::new(Vec::new()));
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(8),
            session_id: Some("sess-201-cue-key".into()),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool()],
        Box::new(PerCallRunner {
            outputs: vec![FIRST.to_string(), SECOND.to_string()],
            next: Mutex::new(0),
        }),
    )
    .with_dynmem(Box::new(CountingRecall {
        queries: queries.clone(),
    }));

    let result = agent.run(vec![user(REQUEST)]).await.unwrap();
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let queries = queries.lock().unwrap();
    let newfile_queries = queries.iter().filter(|q| q.contains("NEWFILE")).count();
    assert_eq!(
        newfile_queries, 2,
        "each cue must fire its own recall; the reordered subject was treated as unchanged: \
         queries={queries:?}"
    );
    eprintln!("WITNESS #201 cue-key reordered-cues=2 recall-queries={newfile_queries}");
}

/// #201 P3 (note 16164 finding 2, converse direction): the key **normalises** whitespace, so a cue
/// that only reshapes its layout — one extra space, a line break — is the same subject and must
/// NOT fire a second recall. A layout edit that minted a new key would be a thrash in an
/// alternating loop: every re-wrap would re-query the store, the opposite failure from the reorder
/// bug above.
///
/// The third cue keeps the arm honest: it differs from `LAYOUT` only in where one space falls, and
/// must fire its own recall. Without that half, a key that stripped whitespace outright (joining
/// `the archive` into `thearchive`) would pass the collapse assertion while silently skipping real
/// changes — the same class of silent skip this note fixed.
#[tokio::test]
async fn a_whitespace_only_cue_edit_does_not_fire_a_second_recall() {
    const BASE: &str = "the archive gate rejects the bundle NEWFILE";
    const LAYOUT: &str = "the  archive gate\nrejects the bundle NEWFILE";
    const WORD_SPLIT: &str = "thearchive gate rejects the bundle NEWFILE";

    // Non-vacuous: the raw strings differ, so the collapse below is a claim about the key rather
    // than a comparison of two identical cues. And the word-split pair is identical only with
    // whitespace stripped, so it reds a key that ignores whitespace entirely.
    assert_ne!(BASE, LAYOUT);
    assert_eq!(
        BASE.split_whitespace().collect::<Vec<_>>(),
        LAYOUT.split_whitespace().collect::<Vec<_>>(),
        "LAYOUT must be a whitespace-only reshape of BASE"
    );
    assert_ne!(LAYOUT, WORD_SPLIT);
    assert_eq!(
        LAYOUT.split_whitespace().collect::<String>(),
        WORD_SPLIT.split_whitespace().collect::<String>(),
        "WORD_SPLIT must differ from LAYOUT only in where the whitespace falls"
    );

    let mut stub = StubProvider::new(Quirks::VANILLA);
    stub = stub.with_script(tool_turn("c0"));
    stub = stub.with_script(tool_turn("c1"));
    stub = stub.with_script(tool_turn("c2"));
    let provider = SharedStub::new(stub.with_script(text_turn("done")));
    let queries = Arc::new(Mutex::new(Vec::new()));
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(8),
            session_id: Some("sess-201-cue-whitespace".into()),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool()],
        Box::new(PerCallRunner {
            outputs: vec![BASE.to_string(), LAYOUT.to_string(), WORD_SPLIT.to_string()],
            next: Mutex::new(0),
        }),
    )
    .with_dynmem(Box::new(CountingRecall {
        queries: queries.clone(),
    }))
    // #76 promoted `JACK_REPEAT_NUDGE`. The arm APPENDS `identical to call N with nothing changed
    // since; its result was …` to a repeated call's RESULT, and that text is this fixture's cue — so
    // an identical repeat stops sharing a cue key and fires its own recall (3 recalls instead of the
    // 1 and 2 asserted below). Declined here: the rows are about the cue key, not the note.
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    // `JACK_POLL_NUDGE` was promoted by the same flip and appends the poll-loop guidance
    // (`WatchOutput`, `run_in_background`) to the FIRST big result — the same cue-shaped problem:
    // BASE came back annotated, so the arm's own layout/word-split rows stopped matching it.
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(vec![user(REQUEST)]).await.unwrap();
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let queries = queries.lock().unwrap();
    let newfile: Vec<&String> = queries.iter().filter(|q| q.contains("NEWFILE")).collect();
    assert_eq!(
        newfile.len(),
        2,
        "the layout-only edit must collapse to one recall and the word-split cue must still fire \
         its own: queries={queries:?}"
    );
    assert_eq!(newfile[0], BASE, "queries={queries:?}");
    assert_eq!(newfile[1], WORD_SPLIT, "queries={queries:?}");
    eprintln!(
        "WITNESS #201 cue-key whitespace-collapse=1 word-split-fires=1 newfile-queries={}",
        newfile.len()
    );
}
