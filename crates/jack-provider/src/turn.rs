//! Assembling a streamed turn's [`Event`] frames into an assistant message.
//!
//! A provider turn arrives as an ordered stream of [`Event`] frames — text deltas, tool-call
//! deltas, usage, a terminal stop. The agent core wants the *result*: the assistant's content
//! blocks, why the turn ended, and what it cost. [`TurnAssembler`] performs that fold, keeping
//! the accumulation (a tool call's arguments arrive split across frames and must be rejoined by
//! id) out of the loop.
//!
//! This is Jack's own, wire-neutral model (plan §5): it only understands [`Event`], never a
//! provider's JSON. The adapter that *produces* the frames is a separate concern.

use crate::event::{ContentBlock, Event, LogprobEntry, StopReason};
use serde_json::Value;

/// Token accounting for a turn, when the provider reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    /// Prompt tokens.
    pub input_tokens: u32,
    /// Completion tokens.
    pub output_tokens: u32,
}

/// A turn's [`Event`] frames, folded into the assistant output they describe.
#[derive(Debug, Clone, PartialEq)]
pub struct AssistantTurn {
    /// The message id, if [`Event::MessageStart`] supplied one.
    pub message_id: Option<String>,
    /// The assistant content — text and tool calls — in emission order.
    pub blocks: Vec<ContentBlock>,
    /// Why the turn ended, if a [`Event::MessageStop`] was seen.
    pub stop_reason: Option<StopReason>,
    /// Token usage, if the provider reported it.
    pub usage: Option<Usage>,
    /// Per-token log probabilities, if the provider reported them (#206/#208). `None` when no
    /// [`Event::Logprobs`] frame arrived.
    pub logprobs: Option<Vec<LogprobEntry>>,
    /// #313: characters of **hidden reasoning** the provider streamed. Thinking is display-only
    /// (#T-24) and is deliberately not assembled into `blocks` — but a reasoning model's thinking
    /// tokens are billed against `max_tokens`, so a turn that spent its whole output budget in
    /// this channel arrives with an **empty** `blocks` and no other trace of why. Counting it here
    /// is what lets the loop name that cause instead of reporting a silent empty turn.
    pub thinking_chars: usize,
}

/// In-progress accumulation for one content block.
#[derive(Debug)]
enum Acc {
    Text(String),
    Tool {
        id: String,
        name: String,
        arguments_json: String,
    },
}

/// Folds a stream of [`Event`] frames into an [`AssistantTurn`].
///
/// Push each frame as it arrives, then call [`TurnAssembler::finish`]. A frame that carries no
/// content ([`Event::MessageStart`], [`Event::Usage`]) still updates the turn's metadata.
#[derive(Debug, Default)]
pub struct TurnAssembler {
    message_id: Option<String>,
    blocks: Vec<Acc>,
    text: String,
    stop_reason: Option<StopReason>,
    usage: Option<Usage>,
    logprobs: Option<Vec<LogprobEntry>>,
    thinking_chars: usize,
}

impl TurnAssembler {
    /// Create an empty assembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold one streamed frame into the turn under construction.
    pub fn push(&mut self, event: &Event) {
        match event {
            Event::MessageStart { id, role: _ } => {
                self.message_id = Some(id.clone());
            }
            Event::TextDelta { text } => self.text.push_str(text),
            // Thinking is display-only (#T-24): it is streamed straight to the observer and is
            // not assembled into the turn's content blocks. #313: its size is still counted,
            // because thinking tokens consume the turn's output budget and are the only evidence
            // left when a cap lands inside this channel.
            Event::ThinkingDelta { text } => self.thinking_chars += text.chars().count(),
            Event::ToolCallDelta {
                id,
                name,
                arguments_json,
            } => {
                self.flush_text();
                match self
                    .blocks
                    .iter_mut()
                    .find(|b| matches!(b, Acc::Tool { id: t, .. } if t == id))
                {
                    Some(Acc::Tool {
                        name: existing,
                        arguments_json: args,
                        ..
                    }) => {
                        if existing.is_empty() {
                            if let Some(n) = name {
                                *existing = n.clone();
                            }
                        }
                        args.push_str(arguments_json);
                    }
                    _ => self.blocks.push(Acc::Tool {
                        id: id.clone(),
                        name: name.clone().unwrap_or_default(),
                        arguments_json: arguments_json.clone(),
                    }),
                }
            }
            Event::Usage {
                input_tokens,
                output_tokens,
            } => {
                self.usage = Some(Usage {
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                });
            }
            Event::Logprobs { entries } => {
                self.logprobs
                    .get_or_insert_with(Vec::new)
                    .extend(entries.iter().cloned());
            }
            Event::MessageStop { stop_reason } => {
                self.stop_reason = Some(stop_reason.clone());
            }
        }
    }

    /// Finish the turn, flushing any trailing text into a block.
    pub fn finish(mut self) -> AssistantTurn {
        self.flush_text();
        let blocks = self
            .blocks
            .into_iter()
            .map(|acc| match acc {
                Acc::Text(text) => ContentBlock::Text { text },
                Acc::Tool {
                    id,
                    name,
                    arguments_json,
                } => ContentBlock::ToolUse {
                    id,
                    name,
                    input: parse_arguments(&arguments_json),
                },
            })
            .collect();
        AssistantTurn {
            message_id: self.message_id,
            blocks,
            stop_reason: self.stop_reason,
            usage: self.usage,
            logprobs: self.logprobs,
            thinking_chars: self.thinking_chars,
        }
    }

    /// Move any buffered text into a block, so subsequent tool blocks keep their order.
    fn flush_text(&mut self) {
        if !self.text.is_empty() {
            self.blocks.push(Acc::Text(std::mem::take(&mut self.text)));
        }
    }
}

/// Parse a tool call's rejoined argument JSON. Streamed arguments may be absent (empty) — for
/// instance a zero-argument tool — in which case the input is [`Value::Null`]. Unparseable
/// arguments also fall back to [`Value::Null`] rather than panicking the assembly.
fn parse_arguments(arguments_json: &str) -> Value {
    if arguments_json.trim().is_empty() {
        return Value::Null;
    }
    serde_json::from_str(arguments_json).unwrap_or(Value::Null)
}

/// Fold a complete set of frames into an [`AssistantTurn`].
pub fn assemble<'a, I>(events: I) -> AssistantTurn
where
    I: IntoIterator<Item = &'a Event>,
{
    let mut asm = TurnAssembler::new();
    for ev in events {
        asm.push(ev);
    }
    asm.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Event, Role};

    fn start() -> Event {
        Event::MessageStart {
            id: "msg_1".into(),
            role: Role::Assistant,
        }
    }

    fn stop(reason: StopReason) -> Event {
        Event::MessageStop {
            stop_reason: reason,
        }
    }

    #[test]
    fn text_before_a_tool_keeps_its_order() {
        let turn = assemble(&[
            start(),
            Event::TextDelta {
                text: "Let me ".into(),
            },
            Event::TextDelta {
                text: "check.".into(),
            },
            Event::ToolCallDelta {
                id: "t1".into(),
                name: Some("read_file".into()),
                arguments_json: "{}".into(),
            },
            stop(StopReason::ToolUse),
        ]);
        assert_eq!(turn.message_id.as_deref(), Some("msg_1"));
        assert_eq!(turn.stop_reason, Some(StopReason::ToolUse));
        assert_eq!(turn.blocks.len(), 2);
        assert_eq!(
            turn.blocks[0],
            ContentBlock::Text {
                text: "Let me check.".into()
            }
        );
        match &turn.blocks[1] {
            ContentBlock::ToolUse { id, name, input } => {
                assert_eq!(id, "t1");
                assert_eq!(name, "read_file");
                assert_eq!(input, &serde_json::json!({}));
            }
            other => panic!("expected tool use, got {other:?}"),
        }
    }

    #[test]
    fn partial_arguments_are_rejoined_by_id() {
        let turn = assemble(&[
            Event::ToolCallDelta {
                id: "t1".into(),
                name: Some("edit".into()),
                arguments_json: "{\"path\":".into(),
            },
            // Interleaved frames for a second call must not corrupt the first.
            Event::ToolCallDelta {
                id: "t2".into(),
                name: Some("grep".into()),
                arguments_json: "{}".into(),
            },
            Event::ToolCallDelta {
                id: "t1".into(),
                name: None,
                arguments_json: "\"a.rs\"}".into(),
            },
        ]);
        assert_eq!(turn.blocks.len(), 2);
        match &turn.blocks[0] {
            ContentBlock::ToolUse { id, input, .. } => {
                assert_eq!(id, "t1");
                assert_eq!(input, &serde_json::json!({ "path": "a.rs" }));
            }
            other => panic!("expected tool use, got {other:?}"),
        }
        // t2 carries no name after its first frame; it keeps the one it was given.
        match &turn.blocks[1] {
            ContentBlock::ToolUse { id, name, .. } => {
                assert_eq!(id, "t2");
                assert_eq!(name, "grep");
            }
            other => panic!("expected tool use, got {other:?}"),
        }
    }

    #[test]
    fn name_only_needed_on_the_first_frame() {
        let turn = assemble(&[
            Event::ToolCallDelta {
                id: "t1".into(),
                name: Some("bash".into()),
                arguments_json: "{\"c".into(),
            },
            Event::ToolCallDelta {
                id: "t1".into(),
                name: None,
                arguments_json: "md\":\"ls\"}".into(),
            },
        ]);
        match &turn.blocks[0] {
            ContentBlock::ToolUse { name, input, .. } => {
                assert_eq!(name, "bash");
                assert_eq!(input, &serde_json::json!({ "cmd": "ls" }));
            }
            other => panic!("expected tool use, got {other:?}"),
        }
    }

    #[test]
    fn usage_and_stop_are_surfaced() {
        let turn = assemble(&[
            start(),
            Event::Usage {
                input_tokens: 12,
                output_tokens: 7,
            },
            stop(StopReason::EndTurn),
        ]);
        assert_eq!(
            turn.usage,
            Some(Usage {
                input_tokens: 12,
                output_tokens: 7
            })
        );
        assert_eq!(turn.stop_reason, Some(StopReason::EndTurn));
        assert!(turn.blocks.is_empty());
    }

    #[test]
    fn missing_arguments_become_null() {
        let turn = assemble(&[Event::ToolCallDelta {
            id: "t1".into(),
            name: Some("noop".into()),
            arguments_json: String::new(),
        }]);
        match &turn.blocks[0] {
            ContentBlock::ToolUse { input, .. } => assert_eq!(input, &Value::Null),
            other => panic!("expected tool use, got {other:?}"),
        }
    }
}
