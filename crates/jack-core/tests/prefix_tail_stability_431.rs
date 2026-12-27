//! #431: the prompt-prefix break — the per-round synthetic tail.
//!
//! The provider's prompt cache matches a byte prefix of the serialized request: everything up to
//! the first byte that changed is served from cache, and the rest is re-uploaded.
//! `Agent::request_messages` appends a run of per-round synthetic blocks AFTER the shaped request:
//! the fold's ledgers (`<read-ledger>`, `<progress-ledger>`, `<findings>`), the mid-turn recall and
//! the trailing harness frames. They are rebuilt from the live transcript on every round, so their
//! bytes legitimately differ from one request of a turn to the next — nothing a cache can hold.
//!
//! What may NOT differ is everything the shaped request owns BEFORE the first such block: the
//! fold's stable prefix and the verbatim tail that precedes the append point. Those are the bytes
//! an earlier request of the turn already sent, and #431's contract is that no byte already sent is
//! rewritten.
//!
//! The assertion is therefore a pair assertion, measured on the serialized **shaped** request (every
//! non-synthetic message, i.e. what the synthetic tail does not own): for two consecutive requests
//! of one turn, the shaped request of the earlier must be a byte prefix of the shaped request of the
//! later. A divergence is a cache miss on every round of the turn, because the provider re-uploads
//! from the divergence instead of reusing the prefix.
//!
//! The fixture is the measured shape (the `jack-1222177.txt` pair that collapsed from
//! `cached_tokens=65664` to `7808`): a folded turn with a finding stated mid-turn, so the ledgers
//! are rebuilt every round, and a run of chunked reads long enough for the fold to engage.

use jack_core::poll_nudge::PollNudgeSettings;
use jack_core::repeat_nudge::RepeatNudgeSettings;
use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, ToolOutput, ToolRunner, TurnOutcome};
use jack_dynmem::{RecallDeps, RecallSource, RecalledItem};
use jack_provider::{
    ContentBlock, Event, Message, Origin, Quirks, Role, StopReason, ToolDefinition,
};
use serde_json::json;

/// What the turn establishes mid-turn; the `<findings>` record is rebuilt around it every round.
const FINDING_LINE: &str =
    "Locked: the ledger records 138 findings rows and the seam that renders them is \
     crates/jack-core/src/read_ledger.rs:74.";

/// The per-round blocks `request_messages` appends after the shaped request. Their bytes are
/// rebuilt from the live transcript on every round, so they are the ONE region allowed to differ
/// between two requests of the same turn.
const PER_ROUND_MARKERS: [&str; 4] = [
    "<progress-ledger>",
    "<read-ledger>",
    "<findings>",
    "<mid-turn-recall>",
];

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

/// The serialized `messages` field of one request, as the provider receives it: every message,
/// synthetic tail included.
fn serialized_messages(request: &jack_provider::Request) -> String {
    let body = jack_provider::encode_request("http://127.0.0.1:8789", request).body;
    let value: serde_json::Value = serde_json::from_str(&body).expect("encoded body is JSON");
    serde_json::to_string(value.get("messages").expect("body carries messages"))
        .expect("messages serialize")
}

/// The serialized `messages` field of the **shaped** request: every message the request owns except
/// the per-round synthetic run (`is_meta`), which `request_messages` appends after the shaped
/// request and which is legitimately rebuilt from the live transcript on every round.
fn serialized_shaped(request: &jack_provider::Request) -> String {
    let shaped = jack_provider::Request {
        messages: request
            .messages
            .iter()
            .filter(|message| !message.is_meta)
            .cloned()
            .collect(),
        ..request.clone()
    };
    let body = jack_provider::encode_request("http://127.0.0.1:8789", &shaped).body;
    let value: serde_json::Value = serde_json::from_str(&body).expect("encoded body is JSON");
    serde_json::to_string(value.get("messages").expect("body carries messages"))
        .expect("messages serialize")
}

/// The per-round block markers present in a serialized request, for the anti-vacuity check.
fn synthetic_markers(serialized: &str) -> Vec<&'static str> {
    PER_ROUND_MARKERS
        .iter()
        .copied()
        .filter(|marker| serialized.contains(marker))
        .collect()
}

/// One recall item, so the fold has a prefix to replace `older` with (invariant 3: no prefix, no
/// fold).
struct FixedRecall;

impl RecallDeps for FixedRecall {
    fn embed_one(&self, _text: &str) -> Option<Vec<f32>> {
        None
    }

    fn search_transcript(
        &self,
        _query_vec: Option<&[f32]>,
        _query_text: &str,
        _k: usize,
    ) -> Vec<RecalledItem> {
        vec![RecalledItem {
            id: "m1".into(),
            text: "the recalled memory text".into(),
            source: RecallSource::Transcript,
            is_prompt: false,
            provenance: jack_dynmem::RecallProvenance::default(),
            links: Vec::new(),
        }]
    }

    fn recall_decisions(&self, _cues: &str, _k: usize) -> Vec<RecalledItem> {
        Vec::new()
    }
}

/// Serves the file in chunks, numbered as the `Read` tool numbers them.
struct ReportRunner;

#[async_trait::async_trait]
impl ToolRunner for ReportRunner {
    async fn run(&self, _call_id: &str, tool: &str, input: &serde_json::Value) -> ToolOutput {
        if tool == "write_file" {
            return ToolOutput {
                harness_authored: false,
                floor_refused: false,
                guard_refused: false,
                refusal: None,
                content: "wrote".into(),
                blocks: None,
                transcript: None,
                is_error: false,
                outcome: None,
            };
        }
        let offset = input
            .get("offset")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1) as usize;
        let limit = input
            .get("limit")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(350) as usize;
        let body = (0..limit)
            .map(|i| {
                let n = offset + i;
                if i == 0 {
                    format!("{n}\tCHUNK-{offset} {}", "x".repeat(90))
                } else {
                    format!("{n}\t{}", "x".repeat(90))
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        ToolOutput {
            harness_authored: false,
            floor_refused: false,
            guard_refused: false,
            refusal: None,
            content: body,
            blocks: None,
            transcript: None,
            is_error: false,
            outcome: None,
        }
    }
}

fn read_call(n: usize, offset: usize, limit: usize, with_finding: bool) -> Vec<Event> {
    let mut round = Vec::new();
    if with_finding {
        round.push(Event::TextDelta {
            text: FINDING_LINE.into(),
        });
    }
    round.push(Event::ToolCallDelta {
        id: format!("read-{n}"),
        name: Some("read_file".into()),
        arguments_json: format!(
            "{{\"file_path\":\"/w/wire.rs\",\"offset\":{offset},\"limit\":{limit}}}"
        ),
    });
    round.push(Event::MessageStop {
        stop_reason: StopReason::ToolUse,
    });
    round
}

fn final_answer(text: &str) -> Vec<Event> {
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

fn write_file_tool() -> ToolDefinition {
    ToolDefinition {
        name: "write_file".into(),
        description: "Write a file".into(),
        input_schema: json!({ "type": "object" }),
    }
}

/// One-line, bounded description of a message: enough to name the block that moved without
/// dumping the whole serialized request.
fn message_preview(message: &Message) -> String {
    let text = message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(" ");
    let uses: Vec<&str> = message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
            _ => None,
        })
        .collect();
    let results: Vec<&str> = message
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
            _ => None,
        })
        .collect();
    let head: String = text.chars().take(60).collect();
    format!(
        "role={:?} meta={} chars={} uses={uses:?} results={results:?} text={head:?}",
        message.role,
        message.is_meta,
        text.len()
    )
}

/// Offset of the first byte at which `after` and `before` differ (or the shorter length).
fn first_divergence(before: &str, after: &str) -> usize {
    let a = before.as_bytes();
    let b = after.as_bytes();
    let mut i = 0usize;
    while i < a.len() && i < b.len() && a[i] == b[i] {
        i += 1;
    }
    i
}

#[tokio::test]
async fn consecutive_requests_share_the_shaped_prefix_bytes() {
    // A completed earlier turn, so the first fold has history in `older` to release.
    let mut history = Vec::new();
    for i in 0..14 {
        history.push(Message {
            role: if i % 2 == 0 {
                Role::User
            } else {
                Role::Assistant
            },
            content: vec![ContentBlock::Text {
                text: format!("earlier turn {i}"),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(user("read wire.rs in chunks and write the map once"));

    // Twenty chunks of 45 lines. Every third round RE-READS the same range, so its payload repeats
    // the round before it — the `deduped=2` shape the measured pair carried.
    let chunks: Vec<(usize, usize)> = (0..20)
        .map(|n| {
            let offset = if n > 0 && n % 3 == 2 {
                (n - 1) * 45 + 1
            } else {
                n * 45 + 1
            };
            (offset, 45)
        })
        .collect();
    let mut provider = StubProvider::new(Quirks::VANILLA);
    for (n, (offset, limit)) in chunks.iter().copied().enumerate() {
        provider = provider.with_script(read_call(n, offset, limit, n == 2));
    }
    provider = provider.with_script(final_answer("the map is written"));
    let provider = SharedStub::new(provider);

    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(40),
            session_id: Some("sess-431-tail".into()),
            context_window: Some(32_000),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool(), write_file_tool()],
        Box::new(ReportRunner),
    )
    .with_dynmem(Box::new(FixedRecall))
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(history).await.expect("stub turn runs");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert!(
        requests.len() >= 4,
        "the turn must issue a run of requests for a consecutive pair to exist, got {}",
        requests.len()
    );

    let bodies: Vec<String> = requests.iter().map(serialized_messages).collect();
    let shaped: Vec<String> = requests.iter().map(serialized_shaped).collect();

    // Anti-vacuity: the fold must have engaged and a per-round block must have been appended, or
    // there is no rebuilt region and the assertion below is about nothing.
    let seen: Vec<Vec<&'static str>> = bodies.iter().map(|body| synthetic_markers(body)).collect();
    assert!(
        seen.iter().any(|markers| !markers.is_empty()),
        "a per-round block must land after the shaped request; no request carried any of \
         {PER_ROUND_MARKERS:?} (messages={:?})",
        requests
            .iter()
            .map(|request| request.messages.len())
            .collect::<Vec<_>>()
    );

    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;
    let mut growth = 0usize;
    let mut recuts = 0usize;
    for index in 0..shaped.len().saturating_sub(1) {
        checked += 1;
        // The shaped request of the earlier round, without its closing `]` so the later round's
        // continuation reads as a prefix.
        let prev = shaped[index]
            .strip_suffix(']')
            .expect("the serialized messages field is a JSON array");
        if shaped[index + 1].starts_with(prev) {
            growth += 1;
            continue;
        }
        // The ONE allowed break: a re-cut. The fold's low-water hysteresis (#407/#431) steps the
        // head forward when the anchored tail outgrows its regrow allowance, so the later request
        // is SHORTER than the earlier one — a new fold, not a rewritten round.
        if shaped[index + 1].len() < prev.len() {
            recuts += 1;
            continue;
        }
        let diverge = first_divergence(prev, &shaped[index + 1]);
        let prev_messages = &requests[index].messages;
        let next_messages = &requests[index + 1].messages;
        let first_msg = prev_messages
            .iter()
            .zip(next_messages.iter())
            .position(|(a, b)| a != b)
            .unwrap_or(prev_messages.len().min(next_messages.len()));
        let context = |body: &str, at: usize| -> String {
            let start = at.saturating_sub(60);
            let end = (at + 160).min(body.len());
            body[start..end].to_string()
        };
        failures.push(format!(
            "pair #{index}→#{}: the shaped request ({} bytes) is NOT a byte prefix of the next \
             request ({} bytes, not a re-cut) — first divergence at byte {diverge} (message \
             {first_msg}).\n  prev[{}]={}\n  next[{}]={}\n  before: {:?}\n  after:  {:?}",
            index + 1,
            prev.len(),
            shaped[index + 1].len(),
            message_preview(&prev_messages[first_msg.min(prev_messages.len() - 1)]),
            first_msg,
            message_preview(&next_messages[first_msg.min(next_messages.len() - 1)]),
            first_msg,
            context(prev, diverge),
            context(&shaped[index + 1], diverge),
        ));
    }

    // Witnesses first: which messages each request carries, so a failure names the flapping
    // round instead of only its byte offset.
    for (index, request) in requests.iter().enumerate() {
        let uses: Vec<String> = request
            .messages
            .iter()
            .flat_map(|message| message.content.iter())
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                _ => None,
            })
            .collect();
        println!(
            "WITNESS #431 request[{index}] shaped_len={} shaped_messages={} meta={} uses={uses:?}",
            shaped[index].len(),
            request
                .messages
                .iter()
                .filter(|message| !message.is_meta)
                .count(),
            request.messages.iter().filter(|m| m.is_meta).count()
        );
    }

    assert!(checked > 0, "no consecutive pair of requests to compare");
    assert!(
        failures.is_empty(),
        "every consecutive request pair of a turn must keep the shaped prefix byte-identical — \
         the per-round blocks may differ, nothing before them may:\n{}",
        failures.join("\n")
    );

    println!(
        "WITNESS #431 pairs_checked={checked} growth={growth} recuts={recuts} messages={:?} \
         synthetic={seen:?}",
        requests
            .iter()
            .map(|request| request.messages.len())
            .collect::<Vec<_>>()
    );
}

/// #431 head flip (msg0/msg1): the folded head must stay byte-stable across consecutive requests of
/// one turn, on both arms that used to flip it.
///
/// Measured in four 0.2.4656 debug logs (29 warm→cold pairs, comment 7882640753): the FIRST block
/// whose hash changed was `msg0` in 3 pairs and `msg1` in 4. The stable prefix hash never changed —
/// it only MOVED between slot 0, 1 and 2. Two writers in `assemble_folded` did it:
///
/// 1. the #337 pin hoisted the live ask to index 0 (`out.insert(0, ask)`), and then
///    `reseat_live_ask` either re-seated that ask to the tail (#416/#434) or returned early once the
///    ask was answered (#402 `ask-reseat-skipped reason=answered`) — so consecutive requests of one
///    turn went `[ask, prefix, tail…]` ↔ `[prefix, tail…, ask]` and the cache broke at index 0;
/// 2. the #458/#490 answer insert at a fixed index 1 slid the stable prefix from index 1 to 2.
///
/// THE CONTRACT: for two consecutive requests of one turn the shaped head — the recalled prefix
/// block the fold emits at index 0 of every folded request — must be byte-identical and stay at
/// index 0. This fixture drives a real turn through both arms: round 1's ask is unanswered (#416
/// re-seat), round 1's reply answers it, so round 2+ takes #402 `reason=answered` and the #458
/// insert fires (the ACK row is evicted from the tail window by the round-2 payloads).
#[tokio::test]
async fn consecutive_requests_keep_the_folded_head_byte_stable() {
    const WINDOW: usize = 16_000;
    const ACK: &str = "Acknowledged: reading wire.rs in chunks now (ACK-431-HEAD)";
    const BRIEF: &str =
        "read wire.rs in chunks and write the map once — live ask of this turn (ASK-431-HEAD)";

    let filler = "filler line that stands in for a large file read\n".repeat(300);

    // A long earlier transcript (so the fold budget is already exceeded at the turn's first
    // request), then the live ask as the newest text-bearing user turn.
    let mut history: Vec<Message> = vec![
        user("an earlier ask"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "an earlier answer".into(),
            }],
            is_meta: false,
            origin: Origin::Operator,
        },
    ];
    for i in 0..6 {
        let id = format!("pre-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: json!({ "file_path": "/w/wire.rs" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: serde_json::Value::String(filler.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(user(BRIEF));

    // Round 1 replies with TEXT + a tool call: the text makes the ask "answered" from round 2 on
    // (the #402 arm), while round 1 itself is still the unanswered #416 opening request.
    let mut provider = StubProvider::new(Quirks::VANILLA);
    for n in 0..8 {
        let mut round = Vec::new();
        if n == 0 {
            round.push(Event::TextDelta { text: ACK.into() });
        }
        round.push(Event::ToolCallDelta {
            id: format!("read-{n}"),
            name: Some("read_file".into()),
            arguments_json: format!(
                "{{\"file_path\":\"/w/wire.rs\",\"offset\":{},\"limit\":45}}",
                n * 45 + 1
            ),
        });
        round.push(Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        });
        provider = provider.with_script(round);
    }
    provider = provider.with_script(final_answer("the map is written"));
    let provider = SharedStub::new(provider);

    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(40),
            session_id: Some("sess-431-head".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool(), write_file_tool()],
        Box::new(ReportRunner),
    )
    .with_dynmem(Box::new(FixedRecall))
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(history).await.expect("stub turn runs");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert!(
        requests.len() >= 4,
        "the turn must issue a run of requests for consecutive pairs to exist, got {}",
        requests.len()
    );

    // Anti-vacuity 1: every request of the turn carries the fold's recalled prefix at index 0, so
    // the head assertion below is about the folded head and not about some unrelated message.
    // This IS the contract too: if the prefix sat at index 1 in every request with the ask hoisted
    // above it, the pair comparison below would hold byte-for-byte and still miss the defect.
    for (index, request) in requests.iter().enumerate() {
        assert!(!request.messages.is_empty(), "request[{index}] is empty");
        let head = message_preview(&request.messages[0]);
        let text = request.messages[0]
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            text.contains("<recalled-memory>"),
            "request[{index}]: the folded prefix must own index 0 on every request of the turn — \
             the live ask must not be hoisted above it (#431 head flip) and the #458 answer insert \
             must not slide it off index 0. Head was {head}"
        );
    }

    // Anti-vacuity 2: the #458 answer insert actually fired on a later request — a text-only
    // assistant copy of the ACK (the original ACK row rides with a tool_use and is evicted from the
    // tail window, so only the INSERTED copy is text-only).
    let answer_inserted = requests.iter().any(|request| {
        request.messages.iter().any(|message| {
            message.role == Role::Assistant
                && !message.is_meta
                && message
                    .content
                    .iter()
                    .all(|block| matches!(block, ContentBlock::Text { .. }))
                && message
                    .content
                    .iter()
                    .filter_map(|block| match block {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
                    .contains("ACK-431-HEAD")
        })
    });
    assert!(
        answer_inserted,
        "the #458/#490 answer insert must have fired on some request of the turn — otherwise the \
         answer-insert arm of this gate is not exercised and the assertion below is about nothing \
         (heads={:?})",
        requests
            .iter()
            .map(|request| message_preview(&request.messages[0]))
            .collect::<Vec<_>>()
    );

    // THE CONTRACT. Consecutive requests of one continued fold must keep the folded head (index 0)
    // byte-identical: the ask must not be hoisted above the prefix, and the #458 answer must land
    // after the ask, never above the prefix.
    let shaped: Vec<String> = requests.iter().map(serialized_shaped).collect();
    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;
    let mut recuts = 0usize;
    for index in 0..requests.len().saturating_sub(1) {
        // The ONE allowed break: a re-cut. The fold's hysteresis steps its head forward when the
        // anchored tail outgrows its regrow allowance, so the later request is shorter — a new
        // fold, not a rewritten round (same allowance the test above makes).
        if shaped[index + 1].len() < shaped[index].len() {
            recuts += 1;
            continue;
        }
        checked += 1;
        let prev_head = &requests[index].messages[0];
        let next_head = &requests[index + 1].messages[0];
        if prev_head == next_head {
            continue;
        }
        let before = serialized_messages(&jack_provider::Request {
            messages: vec![prev_head.clone()],
            ..requests[index].clone()
        });
        let after = serialized_messages(&jack_provider::Request {
            messages: vec![next_head.clone()],
            ..requests[index + 1].clone()
        });
        let diverge = first_divergence(&before, &after);
        failures.push(format!(
            "pair #{index}→#{}: the folded head moved between consecutive requests — first \
             divergence at byte {diverge} of the head.\n  prev[0]={}\n  next[0]={}\n  before: {:?}\n  after:  {:?}",
            index + 1,
            message_preview(prev_head),
            message_preview(next_head),
            &before[diverge.saturating_sub(40)..(diverge + 120).min(before.len())],
            &after[diverge.saturating_sub(40)..(diverge + 120).min(after.len())],
        ));
    }

    for (index, request) in requests.iter().enumerate() {
        println!(
            "WITNESS #431-head request[{index}] first={} messages={}",
            message_preview(&request.messages[0]),
            request.messages.len()
        );
    }

    assert!(
        checked > 0,
        "no consecutive pair of requests to compare (requests={}, recuts={recuts})",
        requests.len()
    );
    assert!(
        failures.is_empty(),
        "consecutive requests of one continued fold must keep the folded head (index 0) \
         byte-identical — the ask must not be hoisted above the prefix, and the #458 answer must \
         not slide it off index 0:\n{}",
        failures.join("\n")
    );
    println!(
        "WITNESS #431-head pairs_checked={checked} recuts={recuts} requests={}",
        requests.len()
    );
}

/// The text a message carries, joined the way the #416 `request final_user` line reads it.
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

/// #431 msg1 (direction 2): the **answered** ask must keep the seat the transcript gives it, not be
/// hoisted above the rows the transcript places before it.
///
/// `assemble_folded` pinned the live ask at the head of the fold's tail (#337) — index 1 under the
/// recalled prefix — and the cap trim can never fold it away from there. Once the model has answered
/// the ask, the transcript still keeps rows BELOW it that the request carries, so the pin put the ask
/// above them: the answered arm showed the ask at index 1 while the unanswered arm re-seats the ask
/// to the tail (#416/#434) and shows the fold's own tail head there. The two arms disagreed about the
/// seat of the *answered* ask — the disagreement this change removes at the source.
///
/// **RED before the change**: the answered request carried the ask at index 1, above the `pre-0`
/// round the transcript places before it, and the #458 acknowledgement sat under a hoisted copy.
#[tokio::test]
async fn consecutive_requests_keep_the_answered_ask_in_transcript_order() {
    const WINDOW: usize = 16_000;
    const ACK: &str = "Acknowledged: reading wire.rs in chunks now (ACK-431-SEAT)";
    const BRIEF: &str =
        "read wire.rs in chunks and write the map once — live ask of this turn (ASK-431-SEAT)";

    let filler = "filler line that stands in for a large file read\n".repeat(300);

    let mut history: Vec<Message> = vec![
        user("an earlier ask"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "an earlier answer".into(),
            }],
            is_meta: false,
            origin: Origin::Operator,
        },
    ];
    for i in 0..6 {
        let id = format!("pre-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: json!({ "file_path": "/w/wire.rs" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: serde_json::Value::String(filler.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(user(BRIEF));

    // Round 1 replies with TEXT + a tool call: the text answers the ask, so every later request of
    // the turn takes the #402 `reason=answered` arm.
    let mut provider = StubProvider::new(Quirks::VANILLA);
    for n in 0..8 {
        let mut round = Vec::new();
        if n == 0 {
            round.push(Event::TextDelta { text: ACK.into() });
        }
        round.push(Event::ToolCallDelta {
            id: format!("read-{n}"),
            name: Some("read_file".into()),
            arguments_json: format!(
                "{{\"file_path\":\"/w/wire.rs\",\"offset\":{},\"limit\":45}}",
                n * 45 + 1
            ),
        });
        round.push(Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        });
        provider = provider.with_script(round);
    }
    provider = provider.with_script(final_answer("the map is written"));
    let provider = SharedStub::new(provider);

    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(40),
            session_id: Some("sess-431-seat".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool(), write_file_tool()],
        Box::new(ReportRunner),
    )
    .with_dynmem(Box::new(FixedRecall))
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(history).await.expect("stub turn runs");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert!(
        requests.len() >= 2,
        "the turn must issue at least two requests for the answered arm to exist, got {}",
        requests.len()
    );

    let ask_at = |request: &jack_provider::Request| -> Option<usize> {
        request
            .messages
            .iter()
            .position(|m| m.role == Role::User && !m.is_meta && text_of(m).trim() == BRIEF)
    };

    for (index, request) in requests.iter().enumerate() {
        println!(
            "WITNESS #431-seat request[{index}] ask_at={:?} msg1={} messages={}",
            ask_at(request),
            message_preview(&request.messages[1]),
            request.messages.len()
        );
    }

    // Anti-vacuity 1: request[0] is the UNANSWERED opening request, where the ask is re-seated to
    // the tail (#416/#434) — so the pair really does straddle the flip.
    let first_ask = ask_at(&requests[0]);
    assert!(
        first_ask.is_some(),
        "request[0] must still carry the live brief (the fold may not evict it)"
    );
    assert_ne!(
        first_ask,
        Some(1),
        "request[0] is the unanswered opening request, so its ask must be re-seated to the tail"
    );

    // Anti-vacuity 2: request[1] really IS the answered arm.
    let answered_ack = requests[1]
        .messages
        .iter()
        .any(|m| m.role == Role::Assistant && !m.is_meta && text_of(m).contains("ACK-431-SEAT"));
    assert!(
        answered_ack,
        "request[1] must carry the assistant's acknowledgement — otherwise the answered arm is not \
         exercised (messages={:?})",
        requests[1]
            .messages
            .iter()
            .map(message_preview)
            .collect::<Vec<_>>()
    );

    // THE CONTRACT: the answered ask keeps its transcript seat — the rows the transcript puts
    // before it stay before it, so index 1 is the fold's tail head on both arms.
    let answered_ask = ask_at(&requests[1])
        .expect("the answered request must still carry the live brief verbatim");
    assert_ne!(
        answered_ask,
        1,
        "the answered ask must not be hoisted to index 1 — it keeps its transcript seat: ask_at={} \
         messages={:?}",
        answered_ask,
        requests[1]
            .messages
            .iter()
            .map(message_preview)
            .collect::<Vec<_>>()
    );
    let copies = requests[1]
        .messages
        .iter()
        .filter(|m| m.role == Role::User && !m.is_meta && text_of(m).trim() == BRIEF)
        .count();
    assert_eq!(
        copies, 1,
        "the ask must be carried exactly once on the answered arm, got {copies}"
    );
    let below = requests[1]
        .messages
        .get(answered_ask + 1)
        .expect("the acknowledgement must still sit under the ask");
    assert!(
        below.role == Role::Assistant && text_of(below).contains("ACK-431-SEAT"),
        "the #458 acknowledgement must sit directly UNDER the ask, got: {}",
        message_preview(below)
    );
}

#[tokio::test]
#[ignore = "not covered by the direction-2 seat agreement: with the answered ask left in its \
            transcript seat, index 1 on the unanswered arm is the oldest kept transcript row \
            (\"an earlier ask\") while index 1 on the answered arm is the fold's own tail head, so \
            this row now measures the fold's tail-head slide, not the answered seat. Covering it \
            needs the answered ask to be the message at index 1 on BOTH arms, which means the fold \
            must emit it there on the unanswered arm too (the #337 pin the direction-2 change \
            removed from the answered arm) — a separate change per the #431 ruling."]
async fn consecutive_requests_keep_msg1_byte_stable_across_the_answered_flip() {
    const WINDOW: usize = 16_000;
    const ACK: &str = "Acknowledged: reading wire.rs in chunks now (ACK-431-MSG1)";
    const BRIEF: &str =
        "read wire.rs in chunks and write the map once — live ask of this turn (ASK-431-MSG1)";

    let filler = "filler line that stands in for a large file read\n".repeat(300);

    // A long earlier transcript (so the fold budget is already exceeded at the turn's first
    // request), then the live ask as the newest text-bearing user turn.
    let mut history: Vec<Message> = vec![
        user("an earlier ask"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "an earlier answer".into(),
            }],
            is_meta: false,
            origin: Origin::Operator,
        },
    ];
    for i in 0..6 {
        let id = format!("pre-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: json!({ "file_path": "/w/wire.rs" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: serde_json::Value::String(filler.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(user(BRIEF));

    // Round 0 replies with TEXT + a tool call: the text makes the ask "answered" from round 1 on
    // (the #402 arm), while round 0's own request is still the unanswered #416 opening request.
    let mut provider = StubProvider::new(Quirks::VANILLA);
    for n in 0..8 {
        let mut round = Vec::new();
        if n == 0 {
            round.push(Event::TextDelta { text: ACK.into() });
        }
        round.push(Event::ToolCallDelta {
            id: format!("read-{n}"),
            name: Some("read_file".into()),
            arguments_json: format!(
                "{{\"file_path\":\"/w/wire.rs\",\"offset\":{},\"limit\":45}}",
                n * 45 + 1
            ),
        });
        round.push(Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        });
        provider = provider.with_script(round);
    }
    provider = provider.with_script(final_answer("the map is written"));
    let provider = SharedStub::new(provider);

    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(40),
            session_id: Some("sess-431-msg1".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool(), write_file_tool()],
        Box::new(ReportRunner),
    )
    .with_dynmem(Box::new(FixedRecall))
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(history).await.expect("stub turn runs");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert!(
        requests.len() >= 2,
        "the turn must issue at least two requests for the flip pair to exist, got {}",
        requests.len()
    );
    for (index, request) in requests.iter().enumerate() {
        assert!(
            request.messages.len() > 1,
            "request[{index}] carries only {} message(s) — index 1 does not exist",
            request.messages.len()
        );
    }

    // Anti-vacuity 1: request 0 really IS the unanswered arm — the ask was re-seated to the tail,
    // so it is NOT at index 1.
    let ask_at = |request: &jack_provider::Request| -> Option<usize> {
        request
            .messages
            .iter()
            .position(|m| m.role == Role::User && !m.is_meta && text_of(m).trim() == BRIEF)
    };
    let first_ask = ask_at(&requests[0]);
    assert!(
        first_ask.is_some(),
        "request[0] must still carry the live brief (the fold is not allowed to evict it)"
    );
    assert_ne!(
        first_ask,
        Some(1),
        "request[0] is the UNANSWERED opening request, so the ask must be re-seated to the tail \
         (#416/#434) rather than left at index 1 — without that this test compares two requests \
         that both took the answered arm and the flip is not exercised"
    );

    // Anti-vacuity 2: request 1 really IS the answered arm — the #458 answered-ask acknowledgment
    // is present as an assistant text copy, which is what the #402 arm leaves in place.
    let answered_ack = requests[1]
        .messages
        .iter()
        .any(|m| m.role == Role::Assistant && !m.is_meta && text_of(m).contains("ACK-431-MSG1"));
    assert!(
        answered_ack,
        "request[1] must carry the assistant's acknowledgement — otherwise the answered arm is not \
         exercised (messages={:?})",
        requests[1]
            .messages
            .iter()
            .map(message_preview)
            .collect::<Vec<_>>()
    );

    // THE CONTRACT. The pair that straddles the flip must keep index 1 byte-identical.
    let shaped: Vec<String> = requests.iter().map(serialized_shaped).collect();
    assert!(
        shaped[1].len() >= shaped[0].len(),
        "pair #0→#1 must not be a re-cut: the fold's hysteresis stepped the head forward, so index \
         1 legitimately moved and this fixture is not measuring the flip (shaped lengths {} → {})",
        shaped[0].len(),
        shaped[1].len()
    );
    let prev = &requests[0].messages[1];
    let next = &requests[1].messages[1];
    let before = serialized_messages(&jack_provider::Request {
        messages: vec![prev.clone()],
        ..requests[0].clone()
    });
    let after = serialized_messages(&jack_provider::Request {
        messages: vec![next.clone()],
        ..requests[1].clone()
    });

    for (index, request) in requests.iter().enumerate() {
        println!(
            "WITNESS #431-msg1 request[{index}] msg1={} messages={}",
            message_preview(&request.messages[1]),
            request.messages.len()
        );
    }

    assert_eq!(
        before,
        after,
        "the message at index 1 must be byte-identical across the unanswered→answered flip — \
         request[0] (unanswered, ask re-seated to the tail) has msg1 = {}\n  request[1] (answered, \
         ask left at its #402 seat) has msg1 = {}\n  before: {before:?}\n  after:  {after:?}",
        message_preview(prev),
        message_preview(next),
    );
}

/// #431 msg1 + msg0: the fold's tail head (index 1) must stand still across a whole run of
/// consecutive requests, including the fold's regrow — only a re-cut may move it.
///
/// `consecutive_requests_share_the_shaped_prefix_bytes` pins the pair property (the shaped bytes
/// are a prefix of the next), `consecutive_requests_keep_the_folded_head_byte_stable` pins index 0
/// (the recalled prefix) and `consecutive_requests_keep_msg1_byte_stable_across_the_answered_flip`
/// pins the flip pair. This row states the rest of the contract the fold's **tail-head anchor plus
/// regrow hysteresis** owes the provider's byte-prefix cache: on a long tool loop the verbatim tail
/// grows a round at a time, and the item the request shows directly under the prefix (index 1) must
/// keep its bytes while the tail regrows.
///
/// A **re-cut** is the one permitted break: the fold re-cuts when the anchored tail outgrows the
/// regrow allowance (`budget - budget / 4`, `compute_plan`), and a re-cut shrinks the shaped
/// request — the tail is re-cut back under the cap. Every other consecutive pair must carry the
/// same bytes at index 1, or the provider re-uploads from index 1 on every round of the turn.
///
/// **What makes this red before the fix:** the opening pair is the unanswered→answered flip, where
/// index 1 is the ask on the answered arm and the tail's first history item on the unanswered arm
/// — and the shaped request only GREW across that pair, so it is not a re-cut.
#[tokio::test]
#[ignore = "not covered by the direction-2 seat agreement: index 1 is now the fold's own tail head \
            on both arms, and THAT head still slides (pre-0 -> pre-1 -> pre-2) because promotion \
            into the anchored head is gated on the eviction unit fitting tail_token_cap / 4, while \
            one unit on this shape is a chunked read round larger than a quarter — so head_len \
            stays 0 and tail_start advances on each cap trim. Covering this row requires widening \
            that promotion gate (direction 1), which the #431 ruling reserved as a separate \
            measured change and explicitly forbade widening here."]
async fn consecutive_requests_keep_the_tail_head_byte_stable_across_a_fold_regrow() {
    // 32k, like `consecutive_requests_share_the_shaped_prefix_bytes`: the regrow allowance is
    // `budget - budget/4` (12000 tokens here) and the continued arm trims the tail to the cap's
    // low-water mark (6000) first, so a round has to be big enough for the tail to cross the
    // allowance between two trims. A 16k window never reaches it and the row would be vacuous.
    const WINDOW: usize = 32_000;
    const ACK: &str = "Acknowledged: reading wire.rs in chunks now (ACK-431-REGROW)";
    const BRIEF: &str =
        "read wire.rs in chunks and write the map once — live ask of this turn (ASK-431-REGROW)";

    let filler = "filler line that stands in for a large file read\n".repeat(300);

    let mut history: Vec<Message> = vec![
        user("an earlier ask"),
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text {
                text: "an earlier answer".into(),
            }],
            is_meta: false,
            origin: Origin::Operator,
        },
    ];
    for i in 0..6 {
        let id = format!("pre-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "read_file".into(),
                input: json!({ "file_path": "/w/wire.rs" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: serde_json::Value::String(filler.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    history.push(user(BRIEF));

    // A long loop: enough rounds for the anchored tail to regrow past the regrow allowance and for
    // the fold to re-cut (that is what `recuts > 0` below checks for).
    let mut provider = StubProvider::new(Quirks::VANILLA);
    for n in 0..24 {
        let mut round = Vec::new();
        if n == 0 {
            round.push(Event::TextDelta { text: ACK.into() });
        }
        round.push(Event::ToolCallDelta {
            id: format!("read-{n}"),
            name: Some("read_file".into()),
            arguments_json: format!(
                "{{\"file_path\":\"/w/wire.rs\",\"offset\":{},\"limit\":45}}",
                n * 45 + 1
            ),
        });
        round.push(Event::MessageStop {
            stop_reason: StopReason::ToolUse,
        });
        provider = provider.with_script(round);
    }
    provider = provider.with_script(final_answer("the map is written"));
    let provider = SharedStub::new(provider);

    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            max_turns: Some(40),
            session_id: Some("sess-431-regrow".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_tools(
        vec![read_file_tool(), write_file_tool()],
        Box::new(ReportRunner),
    )
    .with_dynmem(Box::new(FixedRecall))
    .with_repeat_nudge(RepeatNudgeSettings { nudge: false })
    .with_poll_nudge(PollNudgeSettings {
        nudge: false,
        convert: false,
    });

    let result = agent.run(history).await.expect("stub turn runs");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    let requests = provider.requests();
    assert!(
        requests.len() >= 4,
        "the run must issue several requests for a regrow to be measurable, got {}",
        requests.len()
    );
    for (index, request) in requests.iter().enumerate() {
        assert!(
            request.messages.len() > 1,
            "request[{index}] carries only {} message(s) — index 1 does not exist",
            request.messages.len()
        );
    }

    let shaped: Vec<String> = requests.iter().map(serialized_shaped).collect();
    let mut checked = 0usize;
    let mut recuts = 0usize;
    let mut breaks: Vec<String> = Vec::new();
    for index in 0..requests.len() - 1 {
        let prev = &requests[index].messages[1];
        let next = &requests[index + 1].messages[1];
        let before = serialized_messages(&jack_provider::Request {
            messages: vec![prev.clone()],
            ..requests[index].clone()
        });
        let after = serialized_messages(&jack_provider::Request {
            messages: vec![next.clone()],
            ..requests[index + 1].clone()
        });
        if before == after {
            checked += 1;
            continue;
        }
        // The one permitted break: a re-cut, which shrinks the shaped request (the tail is re-cut
        // back under the cap). A pair that only grew is never a re-cut.
        if shaped[index + 1].len() < shaped[index].len() {
            recuts += 1;
            println!(
                "WITNESS #431-regrow pair #{index}→#{}: re-cut (shaped {} → {}), head moved {} → {}",
                index + 1,
                shaped[index].len(),
                shaped[index + 1].len(),
                message_preview(prev),
                message_preview(next)
            );
            continue;
        }
        let diverge = first_divergence(&before, &after);
        breaks.push(format!(
            "pair #{index}→#{}: index 1 moved between consecutive requests of one fold — \
             first divergence at byte {diverge} of the message (shaped {} → {} bytes, not a \
             re-cut).\n  prev msg1 = {}\n  next msg1 = {}\n  before: {:?}\n  after:  {:?}",
            index + 1,
            shaped[index].len(),
            shaped[index + 1].len(),
            message_preview(prev),
            message_preview(next),
            &before[diverge.saturating_sub(40)..(diverge + 120).min(before.len())],
            &after[diverge.saturating_sub(40)..(diverge + 120).min(after.len())],
        ));
    }

    for (index, request) in requests.iter().enumerate() {
        println!(
            "WITNESS #431-regrow request[{index}] msg1={} messages={}",
            message_preview(&request.messages[1]),
            request.messages.len()
        );
    }
    println!(
        "WITNESS #431-regrow pairs_checked={checked} recuts={recuts} breaks={} requests={}",
        breaks.len(),
        requests.len()
    );

    assert!(
        checked > 0,
        "no consecutive pair of requests to compare (requests={}, recuts={recuts})",
        requests.len()
    );
    assert!(
        checked >= 10,
        "too few consecutive pairs of one fold to pin the regrow (requests={}, checked={checked}): \
         the fixture is too short, so this row would pass without pinning anything",
        requests.len()
    );
    assert!(
        breaks.is_empty(),
        "consecutive requests of one continued fold must keep the tail head (index 1) \
         byte-stable while the tail regrows — only a re-cut may move it:\n{}",
        breaks.join("\n")
    );
}
