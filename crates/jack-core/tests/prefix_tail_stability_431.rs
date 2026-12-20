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
use jack_provider::{ContentBlock, Event, Message, Quirks, Role, StopReason, ToolDefinition};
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

    let bodies: Vec<String> = requests
        .iter()
        .map(|request| serialized_messages(request))
        .collect();
    let shaped: Vec<String> = requests
        .iter()
        .map(|request| serialized_shaped(request))
        .collect();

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
