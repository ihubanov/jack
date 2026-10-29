//! #373: the **sub-agent read budget**.
//!
//! A sub-agent can spend its whole turn reading files and never produce anything. This module
//! watches a child's transcript for that shape: consecutive read-only tool calls since the child
//! last edited anything. Past [`READ_ONLY_BUDGET`] the agent loop appends ONE instruction to that
//! child's next request, telling it to write what it has — or say why it cannot.
//!
//! The instruction is request-only: the live transcript is never mutated, so the loop latches it
//! (see `Agent::append_read_budget`) and it fires once, not once per round.
//!
//! Counting is by TOOL NAME, not by result: the failure this guards is the child spending rounds
//! exploring, whether or not each read succeeded. `Bash` is deliberately not a read here — this
//! repo treats its redirection as a complete write path (`agents::is_read_only_subagent`), so a
//! command is not evidence of reading only.

use jack_provider::{ContentBlock, Message, Role};

/// How many read-only tool calls a sub-agent may make since its last edit before the harness
/// tells it to produce something. Twelve is past a thorough survey (several file views and a
/// search or two) and short of a run that has plainly stopped converging on an answer; it is a
/// nudge to report, never a hard stop — the child may still read more if it says why.
pub(crate) const READ_ONLY_BUDGET: usize = 12;

/// The tools that only inspect the workspace: they cannot change it.
const READ_ONLY_TOOLS: &[&str] = &["Read", "Glob", "Grep", "LS", "NotebookRead"];

/// The tools whose use is an edit: the budget restarts after one.
const WRITE_TOOLS: &[&str] = &["Write", "Edit", "MultiEdit", "NotebookEdit"];

/// The one-time instruction for a child that has read past its budget, or `None` while it is
/// under. Pure: derived from the transcript on every request, so it can never go stale.
pub(crate) fn nudge_message(messages: &[Message]) -> Option<Message> {
    let mut reads = 0usize;
    for message in messages {
        for block in &message.content {
            let ContentBlock::ToolUse { name, .. } = block else {
                continue;
            };
            if WRITE_TOOLS.contains(&name.as_str()) {
                reads = 0;
            } else if READ_ONLY_TOOLS.contains(&name.as_str()) {
                reads += 1;
                if reads >= READ_ONLY_BUDGET {
                    return Some(nudge(reads));
                }
            }
        }
    }
    None
}

/// The instruction itself. It counts the reads so the child can see the budget was measured, and
/// offers the two ways out the operator named: produce, or say why not.
fn nudge(reads: usize) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text {
            text: format!(
                "<read-budget>\n\
                 You have made {reads} read-only tool calls since your last edit and have written \
                 nothing yet. Stop reading now: write the change you have, or report what you \
                 found and why you cannot finish. More reading will not produce a result.\n\
                 </read-budget>"
            ),
        }],
        is_meta: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn call(name: &str) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "c".into(),
                name: name.into(),
                input: Value::Null,
            }],
            is_meta: false,
        }
    }

    #[test]
    fn the_budget_fires_at_the_threshold_and_not_before() {
        let under: Vec<Message> = (0..READ_ONLY_BUDGET - 1).map(|_| call("Read")).collect();
        assert!(
            nudge_message(&under).is_none(),
            "one read under the budget draws no nudge"
        );
        let at: Vec<Message> = (0..READ_ONLY_BUDGET).map(|_| call("Read")).collect();
        let nudge = nudge_message(&at).expect("the threshold read crosses the budget");
        let text: String = nudge
            .content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert!(text.contains("Stop reading now"), "{text}");
        assert!(text.contains("write the change you have"), "{text}");
        assert!(text.contains("why you cannot finish"), "{text}");
    }

    #[test]
    fn an_edit_restarts_the_budget() {
        // Eight reads, an edit, eight reads: sixteen total, but only eight since the edit — the
        // exact shape the negative arm of the agent test pins at the request boundary.
        let mut messages: Vec<Message> = (0..8).map(|_| call("Read")).collect();
        messages.push(call("Edit"));
        messages.extend((0..8).map(|_| call("Read")));
        assert!(
            nudge_message(&messages).is_none(),
            "an edit resets the read count"
        );
    }
}
