//! #416 live witness: the fold runs at the turn's FIRST request, and the turn answers the idle
//! prompt from it.
//!
//! The two unit arms in `agent.rs`
//! (`on_a_turn_opening_request_the_live_ask_is_the_final_user_block`,
//! `an_appended_memory_block_never_displaces_the_live_ask`) stop at `request_messages`: they prove
//! what the shaped request *would* carry. The measured incident (J1 09:27Z) was one step further
//! out — the turn ran and the lane answered "No new task in this turn — only recalled context"
//! because the request's newest user text was a harness block. This test drives the whole loop
//! through the real fold path: a session whose tail is over the window-scaled cap, a fresh idle
//! prompt, a fold at the turn's first (and only) request. The provider is conditioned on that
//! final block, so the assertion is behavioural: if the ask does not ride the wire as the final
//! user block, the model answers as if no prompt arrived and the turn's text is that reflex line,
//! not the answer.
//!
//! **What makes this red before the fix:** the fold pins the ask to the head (#337) and every
//! synthesized block is appended after the shaped request, so the request's final user block is a
//! block, not the ask; the conditioned provider then returns the reflex line.

use std::sync::{Arc, Mutex};

use jack_core::{Agent, AgentConfig, TurnOutcome};
use jack_provider::{
    ContentBlock, Event, EventStream, Message, Origin, Provider, ProviderError, Quirks, Request,
    Role, StopReason,
};
use serde_json::Value;

/// The model's window this fixture pins (#385). The in-turn limits scale with it: the fold
/// engages above `WINDOW / 2` and the verbatim tail is capped at `WINDOW / 4` — so this is a
/// window-scaled cap, not the issue's fixed `CAP = 8000`.
const WINDOW: usize = 24_000;

const LIVE: &str = "J1: the export landed — verify the totals and post the summary";
const ANSWER: &str = "totals verified: 412 rows match the ledger";
const REFLEX: &str = "No new task in this turn — only recalled context.";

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

/// The final **user-role** text block of a request, joined exactly as the #416 debug line reads it.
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

/// A provider that cannot answer without the ask. It reads the **wire** request and replies with
/// [`ANSWER`] only when the final user-role text block is the live prompt; otherwise it returns
/// the reflex line the measured J1 turn produced. That makes "the turn acts on the prompt" a
/// measurement of what the model received, not a property of the transcript.
#[derive(Clone)]
struct AskConditionedProvider {
    live: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl AskConditionedProvider {
    fn new(live: &str) -> Self {
        Self {
            live: live.to_string(),
            requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Provider for AskConditionedProvider {
    fn name(&self) -> &str {
        "ask-conditioned"
    }

    fn quirks(&self) -> Quirks {
        Quirks::VANILLA
    }

    fn stream(&self, request: Request) -> Result<EventStream, ProviderError> {
        let answer = if final_user_text(&request.messages).trim() == self.live {
            ANSWER
        } else {
            REFLEX
        };
        self.requests.lock().unwrap().push(request);
        let events: Vec<Result<Event, ProviderError>> = vec![
            Ok(Event::TextDelta {
                text: answer.into(),
            }),
            Ok(Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            }),
        ];
        Ok(Box::pin(futures_util::stream::iter(events)))
    }
}

/// The process-wide `--debug` sink: the lines are asserted where they are emitted.
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }
}

impl LineRecorder {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

fn witness(line: &str) {
    use std::io::Write as _;
    use std::os::unix::io::FromRawFd as _;
    // Directly onto fd 2: `std::io::stderr()` is the captured handle, and CI must see the line.
    let mut fd2 = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(2) });
    let _ = fd2.write_all(format!("{line}\n").as_bytes());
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

#[tokio::test]
async fn a_folded_first_request_ends_on_the_idle_prompt_and_the_turn_answers_it() {
    let sink = Arc::new(LineRecorder::default());
    assert!(
        jack_provider::debug::install(sink.clone()),
        "this test owns the integration binary's debug sink"
    );

    // The session: an earlier exchange, then a long tool tail (twelve reads) — over both the
    // window's fold budget and its tail cap — and, newest, a fresh idle prompt.
    let read = "filler line that stands in for a large file read\n".repeat(150);
    let mut history = vec![user("an earlier ask"), assistant("an earlier answer")];
    for i in 0..12 {
        let id = format!("read-{i}");
        history.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.clone(),
                name: "Read".into(),
                input: serde_json::json!({ "file_path": "report.md" }),
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id,
                content: Value::String(read.clone()),
                tool_use_result: None,
                is_error: false,
            }],
            is_meta: false,
            origin: Origin::Operator,
        });
    }
    // The idle arrival: a plain user message, merged with nothing.
    history.push(user(LIVE));

    // The shape this test is about — asserted, so a fixture that stopped folding could not pass.
    let limits = jack_dynmem::FoldLimits::for_window(WINDOW);
    let tokens = history_tokens(&history);
    assert!(
        tokens > limits.budget,
        "the tail must be over the fold budget ({tokens} <= {}): {limits:?}",
        limits.budget
    );
    assert!(
        tokens > limits.tail_token_cap,
        "the tail must be over the tail cap ({tokens} <= {})",
        limits.tail_token_cap
    );
    // The cap is window-scaled, not a fixed 8000: at the default window this same session would
    // not even reach the fold budget.
    assert!(
        tokens < jack_dynmem::FoldLimits::for_window(0).budget,
        "the fold must owe its trigger to the pinned window, not to raw size ({tokens})"
    );

    let provider = AskConditionedProvider::new(LIVE);
    let agent = Agent::new(
        Box::new(provider.clone()),
        AgentConfig {
            model: "stub-model".into(),
            session_id: Some("sess-416-live".into()),
            context_window: Some(WINDOW),
            ..Default::default()
        },
    )
    .with_dynmem(Box::new(OneHitRecall));

    let result = agent.run(history).await.expect("the turn completes");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    // 1. The fold ran at the turn's first request — there was only one request, and it carried
    //    the recalled attachment.
    let requests = provider.requests();
    assert_eq!(
        requests.len(),
        1,
        "the turn must end on its first request (a text answer needs no tool round)"
    );
    let request = &requests[0];
    let recalled_at = request
        .messages
        .iter()
        .position(|message| text_of(message).contains("<recalled-memory>"))
        .expect("the fold must engage on the turn's first request");
    assert!(
        recalled_at < request.messages.len() - 1,
        "the recalled block must ride above the live ask"
    );

    // 2. The prompt is the request's final user block, exactly once.
    let last = request.messages.last().expect("a request is never empty");
    assert!(
        last.role == Role::User && !last.is_meta,
        "the final block is the user's own text, not a harness block: {last:?}"
    );
    assert_eq!(
        text_of(last).trim(),
        LIVE,
        "the turn's opening request must END on the live ask"
    );
    let copies = request
        .messages
        .iter()
        .filter(|message| message.role == Role::User && !message.is_meta)
        .filter(|message| text_of(message).trim() == LIVE)
        .count();
    assert_eq!(copies, 1, "exactly one copy of the live ask in the request");

    // 3. The turn ACTED on it: the provider answered only because that final block was the ask.
    let reply = result
        .messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .map(text_of)
        .expect("the turn produced an assistant reply");
    assert_eq!(
        reply, ANSWER,
        "the lane answered as if no prompt arrived — it read {REFLEX:?} off the wire"
    );

    // 4. The log agrees with the wire, and names the fold: one `request final_user` line for the
    //    turn's one request, reading the ask's own length, plus the fold record.
    let lines = sink.lines();
    let request_lines = lines
        .iter()
        .filter(|line| line.starts_with("request final_user"))
        .collect::<Vec<_>>();
    assert_eq!(
        request_lines.len(),
        1,
        "one line per model call: {request_lines:?}"
    );
    let chars = LIVE.chars().count();
    let opening = LIVE.chars().take(40).collect::<String>();
    assert!(
        request_lines[0].contains(&format!("chars={chars} ")),
        "the line must read the ask's own length: {}",
        request_lines[0]
    );
    assert!(
        request_lines[0].contains(&opening),
        "the line's preview must name the ask: {}",
        request_lines[0]
    );
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("jack-fold: folded")),
        "the fold must be named in --debug: {lines:?}"
    );

    witness(&format!(
        "WITNESS #416 arm=live window={WINDOW} tail_tokens={tokens} budget={} cap={} \
         requests=1 ask=final_user_block copies=1 recalled_block=above reply=answer",
        limits.budget, limits.tail_token_cap
    ));
}
