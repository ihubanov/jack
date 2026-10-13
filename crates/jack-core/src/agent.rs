//! The agent loop: prompt → provider stream → tool calls → results → repeat.
//!
//! [`Agent::run`] drives [`Provider::stream`] one turn at a time, folds each turn's frames
//! through [`jack_provider::TurnAssembler`], executes any requested tool calls, feeds their
//! results back, and repeats until a stop condition holds (plan §5). It is contract-first:
//! it talks only to the `Provider` trait and a [`ToolRunner`], so it is exercised here with
//! stub implementations and never needs a real wire adapter.
//!
//! Tool execution is a seam of its own ([`ToolRunner`]) rather than a dependency on the
//! tool crate: the loop needs "given a name and parsed input, produce a result", and that
//! is enough to run a full turn today. The richer `Tool` trait is wired in at M2.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::StreamExt;
use jack_provider::{
    ContentBlock, EventStream, Message, Provider, ProviderError, Request, Role, StopReason,
    StreamPlan, ToolDefinition, TurnAssembler,
};
use serde_json::Value;

use crate::stop::{StopCondition, TurnOutcome};

/// Jack's identity prompt, sent as the request `system` on every turn (#129, #146).
///
/// The reference always sends a non-empty `system` block that establishes its identity
/// (observed: a 4-block list, whose second block is the one-line identity; spec
/// `docs/spec/core/system-prompt.md`). Jack previously sent **no** system block at all, so a
/// model answered from its own priors. Jack sends its own identity instead — a plain, positive
/// statement of who Jack is and how it works, with no vendor names and no negations (#146: a
/// negation keeps the negated entity in context and is weak technique; and naming a vendor is a
/// trace Jack must not carry). This is what Jack *sends*; it cannot guarantee how a model
/// replies (see the spec's non-coverage note).
pub const JACK_SYSTEM_PROMPT: &str =
    "You are Jack — a jack of all trades who lives in the terminal.\n\
\n\
You work on real codebases with real tools: you read files, run commands, and change things that \
matter. Talk like a colleague, not a manual. Be direct, show your work, and say so when you're \
unsure rather than guessing confidently.";

/// Static configuration for an [`Agent`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// Model id, passed through to the provider.
    pub model: String,
    /// Optional system prompt. Defaults to [`JACK_SYSTEM_PROMPT`] so every turn carries Jack's
    /// identity; set to `None` to send no system block, or `Some(..)` to override.
    pub system: Option<String>,
    /// Hard cap on turns (model round-trips) before the loop stops.
    pub max_turns: u32,
    /// Output token cap passed to the provider.
    pub max_tokens: u32,
    /// Whether the caller wants the streaming path. The loop may still fall back to
    /// non-streaming per the provider's [`jack_provider::Quirks::stream_plan`].
    pub stream: bool,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            system: Some(JACK_SYSTEM_PROMPT.to_string()),
            max_turns: 16,
            max_tokens: 4096,
            stream: true,
        }
    }
}

/// The outcome of one tool invocation, as the loop needs to feed it back.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutput {
    /// The result payload sent back to the model as a plain string. Used unless [`Self::blocks`]
    /// is set.
    pub content: String,
    /// Optional `tool_result` content **array** to send in place of [`Self::content`] -- the
    /// additive seam for non-text results (a Read image block, #94). `None` keeps the plain
    /// string shape, so every existing runner is unaffected.
    pub blocks: Option<Value>,
    /// Optional **transcript-only** content: recorded in the returned transcript
    /// ([`RunResult::messages`]) but **never** sent to the model. A document Read puts its binary
    /// `{"type":"pdf","file":{…}}` block here (§3.1: the pdf binary stays in history, the model
    /// gets only the short string in [`Self::content`]). `None` means the wire content is also the
    /// transcript content.
    pub transcript: Option<Value>,
    /// Whether the tool reported failure.
    pub is_error: bool,
}

/// A handle to a subagent spawned in the **background** — returned to the lead the instant the
/// child is dispatched, so the lead's turn does not block on the child's whole run (the free-lead
/// property, plan §0). The id is minted once and reused for the completion notification, so a
/// report is **attributable to the spawn that produced it**.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnHandle {
    /// A stable id for this spawn (minted once, reused on completion).
    pub id: String,
    /// The short description carried from the `Agent` invocation.
    pub description: String,
}

impl SpawnHandle {
    /// Build a handle from an id and the invocation's description.
    pub fn new(id: impl Into<String>, description: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            description: description.into(),
        }
    }
}

/// A background child's **terminal report**, attributed to its [`SpawnHandle`]. This is what a
/// completed teammate folds back to the lead — the result, not the transcript (§5, invariant 9).
#[derive(Debug, Clone, PartialEq)]
pub struct CompletionNotification {
    /// The spawn that produced this report.
    pub handle: SpawnHandle,
    /// The child's final report text.
    pub report: String,
    /// Whether the child ended in failure.
    pub is_error: bool,
}

impl CompletionNotification {
    /// The one user-facing line the lead folds in: the spawn it belongs to, then the report.
    #[must_use]
    pub fn render(&self) -> String {
        let status = if self.is_error { "failed" } else { "completed" };
        format!(
            "[background subagent {} (\"{}\") {status}]\n{}",
            self.handle.id, self.handle.description, self.report
        )
    }
}

/// The scheduler/notification channel `agents.rs:329` names as missing from the spawn seam: where a
/// background child deposits its report (the sink) and where the lead collects it (the source).
/// Cheap to clone; every clone shares one queue, so the runner and the lead can each hold one.
///
/// The lead drains it at the top of every turn ([`Agent::with_background_reports`]), so a child's
/// report reaches the lead **without the user prompting** for it.
#[derive(Debug, Clone, Default)]
pub struct NotificationChannel {
    queue: Arc<Mutex<Vec<CompletionNotification>>>,
}

impl NotificationChannel {
    /// A fresh, empty channel.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Deposit a completed child's report (called by the background scheduler).
    pub fn notify(&self, notification: CompletionNotification) {
        self.queue
            .lock()
            .expect("notification queue poisoned")
            .push(notification);
    }

    /// Take every pending notification, oldest first (called by the lead).
    #[must_use]
    pub fn drain(&self) -> Vec<CompletionNotification> {
        std::mem::take(&mut *self.queue.lock().expect("notification queue poisoned"))
    }

    /// Whether any report is pending, without taking it.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue
            .lock()
            .expect("notification queue poisoned")
            .is_empty()
    }
}

/// Executes a tool call for the loop: name + parsed input → [`ToolOutput`].
#[async_trait]
pub trait ToolRunner: Send + Sync {
    /// Run the named tool with the given parsed input.
    async fn run(&self, tool: &str, input: &Value) -> ToolOutput;
}

/// The terminal state of a [`Agent::run`] call.
#[derive(Debug, Clone, PartialEq)]
pub struct RunResult {
    /// The full transcript, initial messages included.
    pub messages: Vec<Message>,
    /// Why the loop stopped.
    pub outcome: TurnOutcome,
    /// How many provider round-trips the loop made.
    pub turns: u32,
}

/// The agent loop, over a provider (plan §5).
pub struct Agent {
    provider: Box<dyn Provider>,
    config: AgentConfig,
    tools: Vec<ToolDefinition>,
    runner: Box<dyn ToolRunner>,
    reports: Option<NotificationChannel>,
}

impl Agent {
    /// Build an agent over a provider and configuration, with no tools.
    pub fn new(provider: Box<dyn Provider>, config: AgentConfig) -> Self {
        Self {
            provider,
            config,
            tools: Vec::new(),
            runner: Box::new(NoToolRunner),
            reports: None,
        }
    }

    /// Advertise `tools` to the model and run them through `runner`.
    pub fn with_tools(mut self, tools: Vec<ToolDefinition>, runner: Box<dyn ToolRunner>) -> Self {
        self.tools = tools;
        self.runner = runner;
        self
    }

    /// Fold background teammate reports back into this agent's context.
    ///
    /// This is the lead's half of the free-lead seam: the same [`NotificationChannel`] a background
    /// runner deposits into is drained at the top of every turn, so a child's terminal report
    /// reaches the lead on its next turn **without the user prompting for it**, attributed to the
    /// spawn that produced it ([`CompletionNotification::render`]).
    pub fn with_background_reports(mut self, channel: NotificationChannel) -> Self {
        self.reports = Some(channel);
        self
    }

    /// The provider this agent streams through.
    pub fn provider(&self) -> &dyn Provider {
        self.provider.as_ref()
    }

    /// The active configuration.
    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    /// Run the loop to a stop, starting from `messages`.
    ///
    /// Each iteration: assemble a [`Request`] (choosing stream vs. non-stream via the
    /// provider's quirks), stream one turn, append the assistant message, execute any tool
    /// calls and append their results, then repeat. When a turn requests no tools, the
    /// stop-gate decides why the loop ends.
    ///
    /// # Errors
    ///
    /// Propagates [`ProviderError`] from starting a stream; a mid-stream error surfaces as
    /// an `Err` frame and is propagated the same way.
    pub async fn run(&self, messages: Vec<Message>) -> Result<RunResult, ProviderError> {
        let mut messages = messages;
        let mut turns = 0u32;

        loop {
            if turns >= self.config.max_turns {
                return Ok(RunResult {
                    messages,
                    outcome: TurnOutcome::MaxTurns,
                    turns,
                });
            }

            // Fold any teammate that finished since the last turn back into the lead's context,
            // before the model is asked again. This is how a background report reaches the lead
            // without a user prompt (§4.1: required result-return; §7 invariant 9).
            self.fold_background_reports(&mut messages);

            let quirks = self.provider.quirks();
            let streamed = matches!(
                quirks.stream_plan(self.config.stream, !self.tools.is_empty()),
                StreamPlan::Stream
            );

            let mut turn = self.stream_turn(&messages, streamed).await?;
            turns += 1;

            // The streaming path can drop a tool call that the non-streaming path returns
            // for a byte-identical request (the vLLM no-tool-use-in-stream shape). Recover
            // once on the non-streaming path before giving up.
            let mut lost_streamed_call = false;
            if streamed
                && turn.stop_reason == Some(StopReason::ToolUse)
                && tool_calls(&turn.blocks).is_empty()
            {
                lost_streamed_call = true;
                turn = self.stream_turn(&messages, false).await?;
                turns += 1;
            }

            messages.push(Message {
                role: Role::Assistant,
                content: turn.blocks.clone(),
            });

            let calls = tool_calls(&turn.blocks);
            if !calls.is_empty() {
                let mut results = Vec::with_capacity(calls.len());
                for (id, name, input) in calls {
                    let out = self.runner.run(&name, &input).await;
                    // One transcript. `content` is what the model receives (a block array for an
                    // image, else the string); `tool_use_result` is the transcript-only payload (a
                    // document Read's pdf binary) that the wire adapter's send site drops (#107).
                    results.push(ContentBlock::ToolResult {
                        tool_use_id: id,
                        content: out.blocks.unwrap_or(Value::String(out.content)),
                        tool_use_result: out.transcript,
                        is_error: out.is_error,
                    });
                }
                messages.push(Message {
                    role: Role::User,
                    content: results,
                });
                continue;
            }

            let outcome = self.stop_gate(&turn, lost_streamed_call);
            return Ok(RunResult {
                messages,
                outcome,
                turns,
            });
        }
    }

    /// Stream one turn: build the request for the contexed messages and assemble the frames.
    async fn stream_turn(
        &self,
        messages: &[Message],
        streamed: bool,
    ) -> Result<jack_provider::AssistantTurn, ProviderError> {
        let request = Request {
            model: self.config.model.clone(),
            system: self.config.system.clone(),
            messages: messages.to_vec(),
            tools: self.tools.clone(),
            max_tokens: self.config.max_tokens,
            stream: streamed,
        };
        drive(self.provider.stream(request)?).await
    }

    /// Decide why a tool-free turn ends the loop (plan §3).
    fn stop_gate(
        &self,
        turn: &jack_provider::AssistantTurn,
        lost_streamed_call: bool,
    ) -> TurnOutcome {
        // The call was lost on streaming and the non-streaming retry did not recover it.
        if lost_streamed_call {
            return TurnOutcome::StopCondition(StopCondition::StreamedToolCallLost);
        }
        // Narrate-and-stop: the quirk is declared and the tool-free turn's text names a tool.
        if self.provider.quirks().narrates_instead_of_calling
            && turn.stop_reason == Some(StopReason::EndTurn)
            && narration_names_a_tool(turn, &self.tools)
        {
            return TurnOutcome::StopCondition(StopCondition::NarratedToolCall);
        }
        TurnOutcome::EndTurn
    }

    /// Drain the background-report channel and inject anything pending as a lead-visible user
    /// turn. Merged into a trailing user message when one is present (so two user messages never
    /// sit back-to-back), else appended as a fresh one.
    fn fold_background_reports(&self, messages: &mut Vec<Message>) {
        let Some(channel) = &self.reports else {
            return;
        };
        let reports = channel.drain();
        if reports.is_empty() {
            return;
        }
        let text = reports
            .iter()
            .map(CompletionNotification::render)
            .collect::<Vec<_>>()
            .join("\n\n");
        let block = ContentBlock::Text { text };
        match messages.last_mut() {
            Some(last) if last.role == Role::User => last.content.push(block),
            _ => messages.push(Message {
                role: Role::User,
                content: vec![block],
            }),
        }
    }
}

/// A runner used when no tools were configured: every call fails cleanly.
struct NoToolRunner;

#[async_trait]
impl ToolRunner for NoToolRunner {
    async fn run(&self, tool: &str, _input: &Value) -> ToolOutput {
        ToolOutput {
            content: format!("no tool runner configured; cannot run `{tool}`"),
            blocks: None,
            transcript: None,
            is_error: true,
        }
    }
}

/// Drain a turn's event stream into an assembled turn, surfacing any mid-stream error.
async fn drive(mut stream: EventStream) -> Result<jack_provider::AssistantTurn, ProviderError> {
    let mut assembler = TurnAssembler::new();
    while let Some(frame) = stream.next().await {
        match frame {
            Ok(event) => assembler.push(&event),
            Err(err) => return Err(err),
        }
    }
    Ok(assembler.finish())
}

/// Extract `(id, name, input)` for every tool call in the turn, in order.
fn tool_calls(blocks: &[ContentBlock]) -> Vec<(String, String, Value)> {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::ToolUse { id, name, input } => {
                Some((id.clone(), name.clone(), input.clone()))
            }
            _ => None,
        })
        .collect()
}

/// Whether any text block names one of the advertised tools — the narrate-and-stop signal.
fn narration_names_a_tool(turn: &jack_provider::AssistantTurn, tools: &[ToolDefinition]) -> bool {
    tools.iter().any(|def| {
        turn.blocks
            .iter()
            .any(|block| matches!(block, ContentBlock::Text { text } if text.contains(&def.name)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{SharedStub, StubProvider, StubToolRunner};
    use jack_provider::{
        ContentBlock, Event, Message, ProviderError, Quirks, Role, ToolDefinition,
    };

    fn read_file_tool() -> ToolDefinition {
        ToolDefinition {
            name: "read_file".into(),
            description: "Read a file".into(),
            input_schema: serde_json::json!({ "type": "object" }),
        }
    }

    fn agent(provider: SharedStub) -> Agent {
        Agent::new(
            Box::new(provider),
            AgentConfig {
                model: "stub-model".into(),
                ..Default::default()
            },
        )
        .with_tools(
            vec![read_file_tool()],
            Box::new(StubToolRunner::returning("line 1")),
        )
    }

    #[tokio::test]
    async fn scripted_turn_completes_deterministically() {
        let provider = StubProvider::new(Quirks::VANILLA)
            .with_script(vec![
                Event::MessageStart {
                    id: "m1".into(),
                    role: Role::Assistant,
                },
                Event::TextDelta {
                    text: "Let me read the file.".into(),
                },
                Event::ToolCallDelta {
                    id: "c1".into(),
                    name: Some("read_file".into()),
                    arguments_json: "{\"path\":\"a.rs\"}".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::ToolUse,
                },
            ])
            .with_script(vec![
                Event::TextDelta {
                    text: "It has one line.".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::EndTurn,
                },
            ]);

        let result = agent(SharedStub::new(provider))
            .run(vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "read a.rs".into(),
                }],
            }])
            .await
            .unwrap();

        assert_eq!(result.outcome, TurnOutcome::EndTurn);
        assert_eq!(result.turns, 2);
        // user → assistant(tool_use) → user(tool_result) → assistant(text)
        assert_eq!(result.messages.len(), 4);
        assert_eq!(result.messages[1].role, Role::Assistant);
        match &result.messages[2].content[0] {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => {
                assert_eq!(tool_use_id, "c1");
                assert_eq!(content, "line 1");
                assert!(!is_error);
            }
            other => panic!("expected tool result, got {other:?}"),
        }
        match &result.messages[3].content[0] {
            ContentBlock::Text { text } => assert_eq!(text, "It has one line."),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn image_tool_output_rides_as_a_block_array_while_text_stays_a_string() {
        // #94: a runner's `blocks` (the Read image block) must reach the transcript as a
        // `tool_result` content ARRAY; a plain runner keeps the string shape. This is the
        // non-vacuous pair -- the seam does not degrade the common case.
        fn tool_turn_script() -> Vec<Event> {
            vec![
                Event::ToolCallDelta {
                    id: "c1".into(),
                    name: Some("read_file".into()),
                    arguments_json: "{}".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::ToolUse,
                },
            ]
        }
        fn done_script() -> Vec<Event> {
            vec![
                Event::TextDelta {
                    text: "done".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::EndTurn,
                },
            ]
        }
        let image = serde_json::json!([{
            "type": "image",
            "source": { "type": "base64", "data": "AAAA", "media_type": "image/png" }
        }]);
        let provider = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                .with_script(tool_turn_script())
                .with_script(done_script()),
        );
        let agent = agent_with(
            provider,
            StubToolRunner::returning_blocks("image file read", image.clone()),
        );
        let result = agent.run(vec![]).await.unwrap();
        match &result.messages[1].content[0] {
            ContentBlock::ToolResult {
                content, is_error, ..
            } => {
                assert!(!is_error);
                assert_eq!(content, &image, "image blocks must serialize as an array");
            }
            other => panic!("expected tool result, got {other:?}"),
        }

        // The plain (no-blocks) runner still produces a string -- no regression.
        let provider = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                .with_script(tool_turn_script())
                .with_script(done_script()),
        );
        let agent = agent_with(provider, StubToolRunner::returning("line 1"));
        let result = agent.run(vec![]).await.unwrap();
        match &result.messages[1].content[0] {
            ContentBlock::ToolResult { content, .. } => {
                assert_eq!(content, &Value::String("line 1".into()));
            }
            other => panic!("expected tool result, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn document_transcript_payload_is_not_sent_to_the_model() {
        // #107: a document Read's binary block is transcript-only. The returned transcript keeps
        // it, but the NEXT request the model receives carries the short string instead. This is
        // the non-vacuous pair that a single-messages-vector design could not satisfy.
        fn tool_turn_script() -> Vec<Event> {
            vec![
                Event::ToolCallDelta {
                    id: "c1".into(),
                    name: Some("read_file".into()),
                    arguments_json: "{}".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::ToolUse,
                },
            ]
        }
        fn done_script() -> Vec<Event> {
            vec![
                Event::TextDelta {
                    text: "done".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::EndTurn,
                },
            ]
        }
        let pdf = serde_json::json!([{
            "type": "pdf",
            "file": { "filePath": "/w/d.pdf", "base64": "JVBER" }
        }]);
        let provider = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                .with_script(tool_turn_script())
                .with_script(done_script()),
        );
        let agent = agent_with(
            provider.clone(),
            StubToolRunner::returning_transcript("PDF file read: /w/d.pdf (6 bytes)", pdf.clone()),
        );
        let result = agent.run(vec![]).await.unwrap();

        // The returned transcript keeps BOTH: the short content the model saw and the binary
        // block as the transcript-only `tool_use_result` (so `--resume` replays what happened).
        match &result.messages[1].content[0] {
            ContentBlock::ToolResult {
                content,
                tool_use_result,
                ..
            } => {
                assert_eq!(
                    content,
                    &Value::String("PDF file read: /w/d.pdf (6 bytes)".into())
                );
                assert_eq!(
                    tool_use_result,
                    &Some(pdf),
                    "the transcript must keep the pdf binary block"
                );
            }
            other => panic!("expected tool result, got {other:?}"),
        }

        // The wire content the next request builds from is the short string, and the binary rides
        // only in the transcript-only field (the wire adapter projects that field off at the send
        // site -- see jack-provider's `tool_use_result_is_stripped_at_the_send_site`).
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        let mut saw_result = false;
        for message in &requests[1].messages {
            for block in &message.content {
                if let ContentBlock::ToolResult {
                    content,
                    tool_use_result,
                    ..
                } = block
                {
                    assert_eq!(
                        content,
                        &Value::String("PDF file read: /w/d.pdf (6 bytes)".into()),
                        "the model receives the short string"
                    );
                    assert!(
                        tool_use_result.is_some(),
                        "the transcript-only block must stay on the block for resume"
                    );
                    saw_result = true;
                }
            }
        }
        assert!(saw_result, "the request must carry the tool result");
    }

    fn agent_with(provider: SharedStub, runner: StubToolRunner) -> Agent {
        Agent::new(
            Box::new(provider),
            AgentConfig {
                model: "stub-model".into(),
                ..Default::default()
            },
        )
        .with_tools(vec![read_file_tool()], Box::new(runner))
    }

    #[tokio::test]
    async fn streamed_tool_call_lost_hits_gate() {
        // The stream signals ToolUse but never emits a tool call — the vLLM shape — and the
        // non-streaming retry (an empty second script) does not recover it either.
        let provider = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(vec![
            Event::TextDelta {
                text: "Calling the tool now.".into(),
            },
            Event::MessageStop {
                stop_reason: StopReason::ToolUse,
            },
        ]));

        let result = agent(provider.clone()).run(vec![]).await.unwrap();

        assert_eq!(
            result.outcome,
            TurnOutcome::StopCondition(StopCondition::StreamedToolCallLost)
        );
        // Two round-trips: the streamed turn, then the non-streaming retry.
        assert_eq!(result.turns, 2);
        let requests = provider.requests();
        assert_eq!(requests.len(), 2);
        assert!(requests[0].stream);
        assert!(!requests[1].stream, "retry must use the non-streaming path");
    }

    #[tokio::test]
    async fn retry_recovers_the_tool_call_on_non_stream() {
        // Turn 1 streams a ToolUse stop with no call; the non-streaming retry (script 2)
        // returns the call; a final turn (script 3) ends normally.
        let provider = SharedStub::new(
            StubProvider::new(Quirks::VANILLA)
                .with_script(vec![
                    Event::TextDelta {
                        text: "Calling the tool now.".into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::ToolUse,
                    },
                ])
                .with_script(vec![
                    Event::ToolCallDelta {
                        id: "c1".into(),
                        name: Some("read_file".into()),
                        arguments_json: "{}".into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::ToolUse,
                    },
                ])
                .with_script(vec![
                    Event::TextDelta {
                        text: "It has one line.".into(),
                    },
                    Event::MessageStop {
                        stop_reason: StopReason::EndTurn,
                    },
                ]),
        );

        let result = agent(provider.clone()).run(vec![]).await.unwrap();

        assert_eq!(result.outcome, TurnOutcome::EndTurn);
        assert_eq!(result.turns, 3);
        let requests = provider.requests();
        assert!(requests[0].stream);
        assert!(
            !requests[1].stream,
            "recovery must use the non-streaming path"
        );
        // assistant(tool_use) → user(tool_result) → assistant(text)
        match &result.messages[1].content[0] {
            ContentBlock::ToolResult { tool_use_id, .. } => assert_eq!(tool_use_id, "c1"),
            other => panic!("expected tool result, got {other:?}"),
        }
        match &result.messages[2].content[0] {
            ContentBlock::Text { text } => assert_eq!(text, "It has one line."),
            other => panic!("expected text, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn narrate_and_stop_hits_gate() {
        let quirks = Quirks {
            no_stream_toolcalls: false,
            narrates_instead_of_calling: true,
        };
        // Text names a tool but no tool call is emitted; the turn just ends.
        let provider = StubProvider::new(quirks).with_script(vec![
            Event::TextDelta {
                text: "I'll use read_file to open it.".into(),
            },
            Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            },
        ]);

        let result = agent(SharedStub::new(provider)).run(vec![]).await.unwrap();

        assert_eq!(
            result.outcome,
            TurnOutcome::StopCondition(StopCondition::NarratedToolCall)
        );
        assert_eq!(result.turns, 1);
    }

    #[tokio::test]
    async fn mid_stream_error_propagates() {
        let provider = StubProvider::new(Quirks::VANILLA).with_frames(vec![
            Ok(Event::TextDelta { text: "x".into() }),
            Err(ProviderError::Transport("down".into())),
        ]);
        let agent = Agent::new(Box::new(provider), AgentConfig::default());

        let err = agent.run(vec![]).await.unwrap_err();

        assert!(matches!(err, ProviderError::Transport(_)));
    }

    #[tokio::test]
    async fn max_turns_bounds_the_loop() {
        fn tool_turn() -> Vec<Event> {
            vec![
                Event::ToolCallDelta {
                    id: "c".into(),
                    name: Some("read_file".into()),
                    arguments_json: "{}".into(),
                },
                Event::MessageStop {
                    stop_reason: StopReason::ToolUse,
                },
            ]
        }
        // Every turn requests a tool, so only the cap can end the loop.
        let provider = StubProvider::new(Quirks::VANILLA)
            .with_script(tool_turn())
            .with_script(tool_turn());
        let agent = Agent::new(
            Box::new(provider),
            AgentConfig {
                max_turns: 2,
                ..Default::default()
            },
        )
        .with_tools(
            vec![read_file_tool()],
            Box::new(StubToolRunner::returning("x")),
        );

        let result = agent.run(vec![]).await.unwrap();

        assert_eq!(result.outcome, TurnOutcome::MaxTurns);
        assert_eq!(result.turns, 2);
    }

    #[tokio::test]
    async fn background_report_reaches_the_lead_without_a_user_prompt() {
        // A teammate finished while the lead was idle: the scheduler deposited its report,
        // attributed to the spawn that produced it.
        let channel = NotificationChannel::new();
        channel.notify(CompletionNotification {
            handle: SpawnHandle::new("spawn-7", "find the bug"),
            report: "the bug is on line 7".into(),
            is_error: false,
        });

        // The lead opens a fresh turn — NO user prompt about the teammate.
        let provider = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(vec![
            Event::TextDelta {
                text: "Thanks — folding that in.".into(),
            },
            Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            },
        ]));
        let agent = Agent::new(
            Box::new(provider.clone()),
            AgentConfig {
                model: "stub-model".into(),
                ..Default::default()
            },
        )
        .with_background_reports(channel.clone());

        let result = agent
            .run(vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "hi".into() }],
            }])
            .await
            .unwrap();

        // The model's FIRST request carried the attributed report — no user asked for it.
        let folded = provider.requests()[0].messages.iter().any(|m| {
            m.role == Role::User
                && m.content.iter().any(|b| {
                    matches!(b, ContentBlock::Text { text }
                    if text.contains("spawn-7")
                        && text.contains("find the bug")
                        && text.contains("the bug is on line 7"))
                })
        });
        assert!(
            folded,
            "the lead's next request must carry the attributed teammate report"
        );
        assert!(
            channel.is_empty(),
            "the report is drained, not re-folded every turn"
        );
        assert_eq!(result.outcome, TurnOutcome::EndTurn);
    }

    #[tokio::test]
    async fn no_report_channel_means_no_injection() {
        // Non-vacuous pair: without a channel the lead's context is unchanged (a plain run still
        // sends exactly the caller's messages).
        let provider = SharedStub::new(StubProvider::new(Quirks::VANILLA).with_script(vec![
            Event::TextDelta { text: "ok".into() },
            Event::MessageStop {
                stop_reason: StopReason::EndTurn,
            },
        ]));
        let agent = Agent::new(Box::new(provider.clone()), AgentConfig::default());
        agent
            .run(vec![Message {
                role: Role::User,
                content: vec![ContentBlock::Text { text: "hi".into() }],
            }])
            .await
            .unwrap();
        let requests = provider.requests();
        assert_eq!(
            requests[0].messages.len(),
            1,
            "no report seam => no injected turn"
        );
        assert_eq!(requests[0].messages[0].role, Role::User);
    }
}
