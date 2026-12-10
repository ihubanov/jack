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
    /// #599: how many of `output_tokens` went to **hidden reasoning**, when the wire reports the
    /// breakdown. These bill against the same output budget as the answer, so a turn can legally
    /// produce no text at all because thinking consumed the cap. `0` when the provider is silent
    /// about it — an absent breakdown is not evidence that no reasoning happened.
    pub reasoning_tokens: u32,
    /// #661: how many of `input_tokens` came from the provider's **prefix cache**, when its wire
    /// reports the breakdown (`usage.prompt_tokens_details.cached_tokens` in the OpenAI shape).
    ///
    /// A breakdown of `input_tokens`, NOT an extra: that shape counts cached tokens inside
    /// `prompt_tokens`, so this must never be added to it. `None` is "the provider did not say";
    /// `Some(0)` is a reported zero.
    pub cache_read_input_tokens: Option<u32>,
    /// #661: how many of `input_tokens` were **written to** the prefix cache, mirroring
    /// `created_cache_tokens`. Same terms as [`Self::cache_read_input_tokens`]: a breakdown of
    /// `input_tokens`, and `None` (not reported) is distinct from `Some(0)` (reported zero).
    pub cache_creation_input_tokens: Option<u32>,
}

/// A turn's [`Event`] frames, folded into the assistant output they describe.
#[derive(Debug, Clone, PartialEq)]
pub struct AssistantTurn {
    /// The message id, if [`Event::MessageStart`] supplied one.
    pub message_id: Option<String>,
    /// #520: the model id the provider reported for this turn, if its wire carried one.
    pub model: Option<String>,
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
    /// #398: set when a text block spelled a tool call as **markup** and the markup was removed
    /// (or recovered as a [`ContentBlock::ToolUse`]). The stored text is clean either way.
    pub stripped_markup: bool,
    /// #398: set when such markup was present but could not be parsed. The caller drops the turn,
    /// says so, and retries rather than store a fragment as text.
    pub malformed_markup: bool,
    /// #417: set when the turn's **entire** visible text is tool-call markers and the turn carries
    /// no call at all — the reply *narrated* a call that never arrived on the structured channel.
    /// It is not a final answer: the caller retries the model once and never surfaces the text.
    pub marker_only_reply: bool,
    /// §4.4 (#543): set when a tool call carried arguments that **did not parse**. [`parse_arguments`]
    /// answers `Value::Null` for both that case and a legitimately argument-free call, so the input
    /// alone cannot tell them apart — this flag is the only place the difference is recorded, and it
    /// is what the degenerate-reply detector's invalid-tool-call class reads.
    pub unparsed_tool_arguments: bool,
    /// #658: one bounded, already-rendered line per tool call whose arguments did **not** parse —
    /// the call id, the tool, the argument the failure sits in, serde's own error (which carries the
    /// line and column) and a short excerpt around the failure point.
    ///
    /// The bool above answers *whether* the fault happened; this answers *what was wrong*, which is
    /// what the corrective round has to tell the model. It is a plain `String` rather than a
    /// struct so the seam adds no new public type. Each line is truncated here, at the source, so a
    /// multi-megabyte malformed payload can never reach the corrective note intact.
    pub unparsed_tool_argument_notes: Vec<String>,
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
    model: Option<String>,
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
            Event::MessageStart { id, role: _, model } => {
                self.message_id = Some(id.clone());
                self.model = model.clone();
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
                reasoning_tokens,
                cache_read_input_tokens,
                cache_creation_input_tokens,
            } => {
                self.usage = Some(Usage {
                    input_tokens: *input_tokens,
                    output_tokens: *output_tokens,
                    reasoning_tokens: *reasoning_tokens,
                    cache_read_input_tokens: *cache_read_input_tokens,
                    cache_creation_input_tokens: *cache_creation_input_tokens,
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
        let mut blocks = Vec::with_capacity(self.blocks.len());
        let mut stripped_markup = false;
        let mut malformed_markup = false;
        let mut markup_calls = 0usize;
        // §4.4 (#543): a tool call whose rejoined arguments did not parse. Tracked here because the
        // parsed input cannot say so — `parse_arguments` answers `Null` for an unparseable call and
        // for a legitimately argument-free one alike.
        let mut unparsed_tool_arguments = false;
        // #658: the per-call detail behind the flag above — see
        // [`AssistantTurn::unparsed_tool_argument_notes`].
        let mut unparsed_tool_argument_notes: Vec<String> = Vec::new();
        // #417: the visible text this turn would carry, gathered across its text blocks so a
        // reply that is only markers can be recognised as such before it is stored anywhere.
        let mut visible_text = String::new();
        let mut has_tool_use = false;
        for acc in self.blocks {
            match acc {
                Acc::Text(text) => {
                    // #398: a model can spell a tool call in the **text** channel. The whole
                    // assembled block is scanned here (streamed deltas are already joined), so a
                    // markup fragment is never stored as text. A well-formed call is recovered as
                    // a `ToolUse`; unparseable markup is stripped and flagged for a retry.
                    let scan = crate::markup::scan(&text);
                    if scan.malformed {
                        malformed_markup = true;
                    }
                    if scan.cleaned != text || !scan.calls.is_empty() {
                        stripped_markup = true;
                    }
                    if !scan.cleaned.is_empty() {
                        visible_text.push_str(&scan.cleaned);
                        blocks.push(ContentBlock::Text { text: scan.cleaned });
                    }
                    for call in scan.calls {
                        has_tool_use = true;
                        blocks.push(ContentBlock::ToolUse {
                            id: format!("markup_{markup_calls}"),
                            name: call.name,
                            input: call.input,
                        });
                        markup_calls += 1;
                    }
                }
                Acc::Tool {
                    id,
                    name,
                    arguments_json,
                } => {
                    has_tool_use = true;
                    if !arguments_json.trim().is_empty() {
                        if let Err(err) = serde_json::from_str::<Value>(&arguments_json) {
                            unparsed_tool_arguments = true;
                            // #658: record WHAT was wrong, not only that something was. The note
                            // is rendered and truncated here so the core never carries the
                            // malformed payload forward.
                            unparsed_tool_argument_notes.push(describe_argument_failure(
                                &id,
                                &name,
                                &arguments_json,
                                &err,
                            ));
                        }
                    }
                    blocks.push(ContentBlock::ToolUse {
                        id,
                        name,
                        input: parse_arguments(&arguments_json),
                    });
                }
            }
        }
        // #417: a reply with no call whose whole visible text is tool-call markers is a *narrated*
        // call, never a final answer. The predicate is deliberately exact (markers and whitespace
        // only), so ordinary prose — including a one-word answer — is never caught.
        // #417: also when the whole visible text was markup the scan STRIPPED as malformed
        // (`visible_text` empty, `malformed_markup` set). Occurrence 1 is exactly that shape —
        // `parameter` outside an `invoke`, then stray closes — and the visible text is empty only
        // because every token was recognised and removed. Reading the stripped result alone would
        // call it ordinary text and route it to the #398 arm.
        let marker_only_reply = !has_tool_use
            && (crate::markup::is_bare_marker_reply(&visible_text)
                || (malformed_markup && visible_text.trim().is_empty()));
        AssistantTurn {
            message_id: self.message_id,
            model: self.model,
            blocks,
            stop_reason: self.stop_reason,
            usage: self.usage,
            logprobs: self.logprobs,
            thinking_chars: self.thinking_chars,
            stripped_markup,
            malformed_markup,
            marker_only_reply,
            unparsed_tool_arguments,
            unparsed_tool_argument_notes,
        }
    }

    /// Move any buffered text into a block, so subsequent tool blocks keep their order.
    fn flush_text(&mut self) {
        if !self.text.is_empty() {
            self.blocks.push(Acc::Text(std::mem::take(&mut self.text)));
        }
    }
}

/// #658: how much of the failed argument text is quoted back in a failure note.
///
/// Small on purpose: the note is fed to the model as a corrective instruction, and the fault is
/// always structural (a quote, a brace, a trailing comma), so the bytes AROUND the failure point
/// identify it. The payload itself is never carried forward — a model that emitted a 40 KB
/// arguments string must not pay to read it back.
const ARGUMENT_EXCERPT_CHARS: usize = 120;

/// Render the one-line, bounded description of a tool call whose arguments did not parse.
///
/// Answers what the model needs to repair the call: WHICH call (id and tool name) and WHAT the
/// parser said — serde's message already carries `line N column M`, which is the position. A short
/// excerpt centred on the failure point follows, so the model can see the offending character
/// rather than guess at it, and from the position plus the excerpt the offending field is locatable.
///
/// Deliberately does NOT claim to name the argument field: serde's error does not carry a field
/// path, and guessing one from the excerpt would sometimes be wrong. The position and the excerpt
/// are facts; a field name would be a guess.
///
/// Truncation is by `char`, never by byte, so a multi-byte payload cannot be sliced mid-character.
fn describe_argument_failure(
    call_id: &str,
    tool: &str,
    arguments_json: &str,
    err: &serde_json::Error,
) -> String {
    let tool = if tool.is_empty() { "<unnamed>" } else { tool };
    let column = err.column();
    // serde reports a 1-based column into the argument text. `chars()` (not bytes) is what that
    // column counts for the excerpt window, so a payload of non-ASCII text still lands on the
    // failure point.
    let chars: Vec<char> = arguments_json.chars().collect();
    let around = column.saturating_sub(1).min(chars.len());
    let start = around.saturating_sub(ARGUMENT_EXCERPT_CHARS / 2);
    let end = (start + ARGUMENT_EXCERPT_CHARS).min(chars.len());
    let mut excerpt: String = chars[start..end].iter().collect();
    if end < chars.len() {
        excerpt.push('…');
    }
    if start > 0 {
        excerpt.insert(0, '…');
    }
    format!(
        "call {call_id} ({tool}): arguments are not one JSON object — {err}; near {:?}",
        excerpt
    )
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
            model: None,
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
                reasoning_tokens: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
            },
            stop(StopReason::EndTurn),
        ]);
        assert_eq!(
            turn.usage,
            Some(Usage {
                input_tokens: 12,
                output_tokens: 7,
                reasoning_tokens: 0,
                cache_read_input_tokens: None,
                cache_creation_input_tokens: None,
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

    #[test]
    fn text_channel_markup_becomes_a_call_and_never_stays_text() {
        // #398: the model spelled the call as markup in the text channel. The span is split
        // across two deltas, as a real stream would deliver it — the assembler joins them
        // before scanning.
        let turn = assemble(&[
            start(),
            Event::TextDelta {
                text: "Checking. <function_calls><invoke name=\"bash\">".into(),
            },
            Event::TextDelta {
                text: "<parameter name=\"cmd\">ls</parameter></invoke></function_calls>".into(),
            },
            stop(StopReason::ToolUse),
        ]);
        assert!(turn.stripped_markup);
        assert!(!turn.malformed_markup);
        assert_eq!(
            turn.blocks[0],
            ContentBlock::Text {
                text: "Checking. ".into()
            }
        );
        match &turn.blocks[1] {
            ContentBlock::ToolUse { name, input, .. } => {
                assert_eq!(name, "bash");
                assert_eq!(input, &serde_json::json!({ "cmd": "ls" }));
            }
            other => panic!("expected tool use, got {other:?}"),
        }
    }

    #[test]
    fn a_recorded_marker_only_reply_is_flagged_as_not_an_answer() {
        // #417: recorded verbatim in session 11202186 (build g86a69197) — the entire reply, which
        // the loop used to store and show as the final answer.
        let turn = assemble(&[
            start(),
            Event::TextDelta {
                text: "\n</ invoke>\n</calls>".into(),
            },
            stop(StopReason::EndTurn),
        ]);
        assert!(
            turn.marker_only_reply,
            "a reply that is only tool-call markers is not a final answer"
        );
        // #398 never flagged this one: neither token is in its vocabulary, so the retry could not
        // have fired from that path — this flag is what keeps the text from being an answer.
        assert!(!turn.malformed_markup);
    }

    #[test]
    fn a_short_answer_or_prose_with_a_tag_is_not_marker_only() {
        for text in ["Excel", "the tag is </calls>", "   \n"] {
            let turn = assemble(&[
                start(),
                Event::TextDelta { text: text.into() },
                stop(StopReason::EndTurn),
            ]);
            assert!(
                !turn.marker_only_reply,
                "{text:?} must stay an ordinary reply"
            );
        }
    }

    #[test]
    fn a_recovered_call_is_a_tool_turn_not_a_narrated_reply() {
        let turn = assemble(&[
            start(),
            Event::TextDelta {
                text: "</calls>\n<invoke name=\"bash\"><parameter name=\"cmd\">ls</parameter>\
                       </invoke>"
                    .into(),
            },
            stop(StopReason::ToolUse),
        ]);
        assert!(
            !turn.marker_only_reply,
            "a turn that carries a call is not marker-only"
        );
        assert!(
            turn.blocks
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolUse { .. })),
            "the well-formed call was recovered"
        );
    }

    #[test]
    fn malformed_text_markup_is_stripped_and_flagged() {
        // The observed leak: the reply tail is a bare `</parameter>` / `</invoke>` fragment.
        // It must not be stored as text; the flag tells the loop to drop and retry.
        let turn = assemble(&[
            start(),
            Event::TextDelta {
                text: "results: kledger </parameter></invoke>".into(),
            },
            stop(StopReason::EndTurn),
        ]);
        assert!(turn.malformed_markup);
        assert!(turn.stripped_markup);
        for block in &turn.blocks {
            if let ContentBlock::Text { text } = block {
                assert!(
                    !text.contains("parameter"),
                    "markup leaked into text: {text:?}"
                );
                assert!(
                    !text.contains("invoke"),
                    "markup leaked into text: {text:?}"
                );
            }
        }
    }
}
