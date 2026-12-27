//! #458: a folded request must not re-present an already-acknowledged brief as a NEW, unanswered
//! user ask.
//!
//! Measured on a live lane (build 0.2.3963, session `8c5a2fc5-…`): the same standing-rule brief was
//! acknowledged once, then re-acknowledged every few rounds (`Acknowledged: …` ×5) while work
//! stalled. The request assembly is the cause:
//!
//! * `assemble_folded` pins the live ask at **index 0** of every folded request (the #337 pin), and
//! * the assistant's acknowledgement of it — which sits right after the brief in the transcript —
//!   is folded **out** of the kept tail, so the request carries the brief and nothing that answers
//!   it.
//!
//! The model therefore reads the brief as an unanswered opening user turn on every round and
//! acknowledges it again. `reseat_live_ask` cannot repair this: its #402 arm skips an ask the model
//! has already answered, so nothing moves the ask off the head and nothing puts the answer back
//! beside it.
//!
//! The gate is the deterministic reading of the assembled request, not the model's prose: for a
//! folded request that carries the brief as the live ask, the acknowledgement the brief already
//! received must be carried with it — below it, where a reply sits. **RED on `origin/main`**: main
//! carries the brief at index 0 with no acknowledgement anywhere in the request.

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};
use serde_json::Value;

/// A narrow window so the fold engages on a fixture small enough to read: the fold triggers above
/// `WINDOW / 2` and the verbatim tail is capped at `WINDOW / 4` (#385).
const WINDOW: usize = 16_000;

/// The standing-rule brief the operator sent, and the model's one acknowledgement of it.
const BRIEF: &str = "Standing rule until the background-shell bug is fixed: run every watcher in \
the foreground and never through an output-swallowing pipe";
const ACK: &str = "Acknowledged: I'll run the watcher in the foreground and wait on the log \
(ACK-SENTINEL-458)";
const ACK_SENTINEL: &str = "ACK-SENTINEL-458";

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

/// The measured acknowledgement shape: the text rides with TWO `tool_use` blocks, as it did on the
/// live lane (#490 review).
fn assistant_with_two_tools(text: &str, ids: [&str; 2]) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Text { text: text.into() },
            ContentBlock::ToolUse {
                id: ids[0].into(),
                name: "read_file".into(),
                input: serde_json::json!({ "file_path": "src/watcher.rs" }),
            },
            ContentBlock::ToolUse {
                id: ids[1].into(),
                name: "read_file".into(),
                input: serde_json::json!({ "file_path": "src/pipe.rs" }),
            },
        ],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn tool_use(id: &str) -> Message {
    Message {
        role: Role::Assistant,
        content: vec![ContentBlock::ToolUse {
            id: id.into(),
            name: "read_file".into(),
            input: serde_json::json!({ "file_path": "src/watcher.rs" }),
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn tool_result(id: &str, filler: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::ToolResult {
            tool_use_id: id.into(),
            content: Value::String(filler.into()),
            tool_use_result: None,
            is_error: false,
        }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn two_tool_results(ids: [&str; 2], fillers: [&str; 2]) -> Message {
    Message {
        role: Role::User,
        content: ids
            .iter()
            .zip(fillers)
            .map(|(id, filler)| ContentBlock::ToolResult {
                tool_use_id: (*id).into(),
                content: Value::String(filler.into()),
                tool_use_result: None,
                is_error: false,
            })
            .collect(),
        is_meta: false,
        origin: Origin::Operator,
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

/// The same ruler the fold measures with (`history_tokens` in `agent.rs`).
fn history_tokens(messages: &[Message]) -> usize {
    messages
        .iter()
        .map(|message| jack_context::estimate_tokens(&message.content))
        .sum::<u64>() as usize
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

/// A recall stub that always answers, so the fold has a prefix to replace `older` with (invariant
/// 3: no prefix, no fold) — the same stub the #434 gate uses.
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
            id: "recall:458".into(),
            text: "an older recalled note from a previous turn".into(),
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

#[tokio::test]
async fn a_folded_request_carries_the_acknowledgement_of_the_brief_it_presents() {
    // The measured transcript shape: the brief, the acknowledgement that answered it, then a long
    // tool loop whose rounds are what the fold keeps.
    let filler = "filler line that stands in for a large file read\n".repeat(300);
    let mut history = vec![user(BRIEF), assistant(ACK)];
    for i in 0..8 {
        let id = format!("read-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: serde_json::json!({ "file_path": "src/watcher.rs" }),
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

    // Fail-closed: a fixture that no longer reaches the fold is not the shape under test.
    let tokens = history_tokens(&history);
    let limits = jack_dynmem::FoldLimits::for_window(WINDOW);
    assert!(
        tokens > limits.budget,
        "the transcript must be past the fold budget ({tokens} <= {})",
        limits.budget
    );

    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA).with_script(text_turn("swept the watchers")),
    );
    let agent = Agent::new(
        Box::new(stub.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-458-answered-brief".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall));

    let result = agent.run(history).await.expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = stub.requests();
    assert_eq!(requests.len(), 1, "one model call for the one request");
    let folded = &requests[0].messages;

    // Fail-closed: this is the folded shape, and the brief is still carried verbatim (#337).
    assert!(
        folded
            .iter()
            .any(|m| message_text(m).contains("<recalled-memory>")),
        "the fold must have engaged on this request, or the fixture is not the measured shape: \
         {folded:#?}"
    );
    let brief_pos = folded
        .iter()
        .position(|m| m.role == Role::User && !m.is_meta && message_text(m).trim() == BRIEF)
        .unwrap_or_else(|| {
            panic!(
                "the folded request must still carry the live brief verbatim (#337): {folded:#?}"
            )
        });

    // THE CONTRACT. The request presents the brief as its live ask, so it must also carry the
    // acknowledgement that brief already received — otherwise the brief reads as a brand-new,
    // unanswered opening user turn and the model acknowledges it again (#458).
    let ack_pos = folded
        .iter()
        .position(|m| message_text(m).contains(ACK_SENTINEL));
    assert!(
        ack_pos.is_some(),
        "RED: the folded request presents the brief at index {brief_pos} as a new, unanswered \
         user ask — the acknowledgement it already received is folded out of the tail and nothing \
         in the request says the brief was answered, so the model re-acknowledges it every round \
         (#458). request: {folded:#?}"
    );
    assert!(
        ack_pos.expect("asserted present above") > brief_pos,
        "the acknowledgement must ride BELOW the brief it answers, or it does not read as a reply \
         (brief@{brief_pos}): {folded:#?}"
    );
    // A second guard: the acknowledgement is the transcript's own copy, and it must be the only
    // copy in the request.
    let copies = folded
        .iter()
        .filter(|m| message_text(m).contains(ACK_SENTINEL))
        .count();
    assert_eq!(
        copies, 1,
        "exactly one copy of the acknowledgement, like the ask it answers (#337): {folded:#?}"
    );
}

/// **#490 review, the measured shape**: the acknowledgement is TEXT PLUS TWO `tool_use` blocks, and
/// the fold's cut lands immediately after the brief — so the ORIGINAL acknowledgement survives in the
/// tail. The guard must then recognise it as already present instead of inserting a text-only clone
/// beside it (which made the model see the same acknowledgement twice).
///
/// The first test cannot see this: its acknowledgement is text-only and the fold evicts it, so `out`
/// holds no copy to collide with.
#[tokio::test]
async fn a_text_plus_two_tool_use_ack_is_not_duplicated_beside_itself() {
    // Sized so the token cut falls between the brief and the acknowledgement: the tail (ack + its two
    // results + the tool rounds) sits well under `tail_token_cap` (WINDOW/4 = 4000) while the brief
    // alone is over the budget (WINDOW/2 = 8000).
    let brief = format!("{BRIEF} {}", "background rule detail line. ".repeat(1200));
    let ack_a = "a".repeat(200);
    let ack_b = "b".repeat(200);
    let mut history = vec![
        user(&brief),
        assistant_with_two_tools(ACK, ["ack-0", "ack-1"]),
        two_tool_results(["ack-0", "ack-1"], [&ack_a, &ack_b]),
    ];
    for i in 0..7 {
        let id = format!("read-{i}");
        history.push(tool_use(&id));
        history.push(tool_result(
            &id,
            &format!("round {i} payload {}", "c".repeat(180)),
        ));
    }

    // Fail-closed: the fold engages, and the cut leaves the ORIGINAL acknowledgement in the tail.
    let tokens = history_tokens(&history);
    let limits = jack_dynmem::FoldLimits::for_window(WINDOW);
    assert!(
        tokens > limits.budget,
        "the transcript must be past the fold budget ({tokens} <= {})",
        limits.budget
    );
    let tail_tokens = history_tokens(&history[1..]);
    assert!(
        tail_tokens <= limits.tail_token_cap,
        "the tail must fit the cap so the cut lands right after the brief ({tail_tokens} > {})",
        limits.tail_token_cap
    );
    assert!(
        tail_tokens + history_tokens(&history[..1]) > limits.tail_token_cap,
        "the brief alone must not fit the cap, or the cut would not land after it \
         ({tail_tokens} + {} <= {})",
        history_tokens(&history[..1]),
        limits.tail_token_cap
    );

    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA).with_script(text_turn("swept the watchers")),
    );
    let agent = Agent::new(
        Box::new(stub.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-458-ack-with-tools".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall));

    let result = agent.run(history).await.expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = stub.requests();
    assert_eq!(requests.len(), 1, "one model call for the one request");
    let folded = &requests[0].messages;

    // Fail-closed: the fold engaged, and the original acknowledgement (text + two tool_use blocks)
    // is still in the request — this is the shape where the text-only clone would collide with it.
    assert!(
        folded
            .iter()
            .any(|m| message_text(m).contains("<recalled-memory>")),
        "the fold must have engaged on this request: {folded:#?}"
    );
    assert!(
        folded.iter().any(|m| message_text(m).contains(ACK_SENTINEL)
            && m.content
                .iter()
                .any(|b| matches!(b, ContentBlock::ToolUse { .. }))),
        "the original acknowledgement (text + tool_use) must survive the cut in the tail, or this is \
         not the shape under test: {folded:#?}"
    );

    // THE CONTRACT. Exactly one copy of the acknowledgement: the guard must see the original — which
    // carries `tool_use` blocks — as the same acknowledgement, not as something else.
    let copies = folded
        .iter()
        .filter(|m| message_text(m).contains(ACK_SENTINEL))
        .count();
    assert_eq!(
        copies, 1,
        "the folded request carries the acknowledgement {copies} times — the guard compared a \
         text-only clone against the full message, so the original (text + two tool_use blocks) \
         never matched and a second copy was inserted beside it (#490 review): {folded:#?}"
    );
}
