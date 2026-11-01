//! #434 cause 2: the per-turn **progress ledger**.
//!
//! The fold keeps a bounded verbatim tail. Once a tool round leaves that tail, the model cannot
//! see that the turn already ran it — and the measured lane did exactly that: J2 re-fetched the
//! same issue about twenty times and re-confirmed the same row of the same file three times
//! (#434, 561 calls, zero diff). The read ledger (#339) is the same idea for reads; this is its
//! counterpart for **actions**: the commands, writes and non-file tools the current turn has
//! already taken.
//!
//! It is rebuilt from the **live transcript** on every request, so it is refreshed after every
//! round and cannot be folded — the request assembler adds it after the fold, exactly like the
//! read ledger. It lists actions only: a file read stays the read ledger's line, so the two
//! ledgers never say the same thing twice. When one action ran more than once, its step list
//! carries every run: that repetition is the quantity the model cannot see once the rounds are
//! folded away.

use jack_provider::{ContentBlock, Message, Role};
use serde_json::Value;

use crate::read_ledger;

/// The most distinct actions one ledger renders. Beyond the measured workload; the overflow line
/// still states that the actions ran, so the model never gains a "never ran it" belief from the cap.
const MAX_ACTIONS: usize = 48;

/// How many run-steps one repeated action names before it says "+N more".
const MAX_STEPS_LISTED: usize = 8;

/// How much of an action's argument a line quotes.
const ARG_CHARS: usize = 160;

/// The ledger for the turn in flight, or `None` when the turn has taken no action the read ledger
/// does not already record.
pub(crate) fn progress_message(messages: &[Message]) -> Option<Message> {
    let text = summary(messages)?;
    Some(Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text }],
        is_meta: true,
    })
}

/// One distinct action, with every step it ran at.
#[derive(Debug, Clone)]
struct Action {
    name: String,
    args: String,
    failed: bool,
    steps: Vec<usize>,
}

/// Render the progress text. Public-in-crate for the request assembler's tests.
pub(crate) fn summary(messages: &[Message]) -> Option<String> {
    let start = jack_dynmem::live_ask_index(messages)?;
    let turn = &messages[start..];
    let results = read_ledger::result_index(turn);
    let mut actions: Vec<Action> = Vec::new();
    let mut step = 0usize;
    for message in turn {
        // A step is one assistant round that issued at least one tool call — the same ruler the
        // read ledger uses, so a line in either ledger names the same step.
        if message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::ToolUse { .. }))
        {
            step += 1;
        }
        for block in &message.content {
            let ContentBlock::ToolUse { id, name, input } = block else {
                continue;
            };
            // A call whose result never came back has not completed; it is not evidence of an
            // action, the same rule the read ledger applies to a failed read.
            let Some((_, failed)) = results.get(id.as_str()) else {
                continue;
            };
            // Reads are the read ledger's business — never restate them here.
            if read_ledger::is_read_tool(name) || read_ledger::shell_read(input).is_some() {
                continue;
            }
            let args = args_of(input);
            if let Some(action) = actions
                .iter_mut()
                .find(|action| action.name.as_str() == name.as_str() && action.args == args)
            {
                action.steps.push(step);
                action.failed |= *failed;
            } else {
                actions.push(Action {
                    name: name.clone(),
                    args,
                    failed: *failed,
                    steps: vec![step],
                });
            }
        }
    }
    if actions.is_empty() {
        return None;
    }
    Some(render(&actions))
}

/// The compact argument an action line quotes, from the first recognised key. A command keeps its
/// text; a write names its path. Collapsed to one line so a heredoc (or a pretty-printed JSON body)
/// cannot break the ledger's shape.
fn args_of(input: &Value) -> String {
    const KEYS: [&str; 10] = [
        "command",
        "cmd",
        "file_path",
        "path",
        "pattern",
        "query",
        "url",
        "description",
        "topic",
        "prompt",
    ];
    for key in KEYS {
        let Some(value) = input.get(key).and_then(Value::as_str) else {
            continue;
        };
        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
        if !value.is_empty() {
            return read_ledger::truncate_chars(&value, ARG_CHARS);
        }
    }
    String::new()
}

fn steps_label(steps: &[usize]) -> String {
    match steps {
        [one] => format!("step {one}"),
        many => {
            let shown = many
                .iter()
                .take(MAX_STEPS_LISTED)
                .map(usize::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            if many.len() > MAX_STEPS_LISTED {
                format!("steps {shown} (+{} more)", many.len() - MAX_STEPS_LISTED)
            } else {
                format!("steps {shown}")
            }
        }
    }
}

fn render(actions: &[Action]) -> String {
    let mut out = String::from(
        "<progress-ledger>\n\
         Record of the tool actions you have ALREADY taken in this turn, rebuilt from the live \
         transcript — including actions whose output has since been folded out of the conversation. \
         This ledger is authoritative: make any report to the user about what you have run or \
         changed from this ledger, not from memory. Do not run an action listed here again to check \
         whether it already happened.\n\
         A line that names more than one step is one action you repeated; the step list is every \
         time it ran.\n",
    );
    for action in actions.iter().take(MAX_ACTIONS) {
        out.push_str("- ");
        out.push_str(&steps_label(&action.steps));
        out.push_str(": ");
        out.push_str(&action.name);
        if !action.args.is_empty() {
            out.push_str(" `");
            out.push_str(&action.args);
            out.push('`');
        }
        out.push_str(if action.failed {
            " → failed"
        } else {
            " → ok"
        });
        if action.steps.len() > 1 {
            out.push_str(&format!(
                " ({} runs — do not repeat it to check)",
                action.steps.len()
            ));
        }
        out.push('\n');
    }
    if actions.len() > MAX_ACTIONS {
        out.push_str(&format!(
            "- (+{} more actions run earlier this turn)\n",
            actions.len() - MAX_ACTIONS
        ));
    }
    out.push_str("</progress-ledger>");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(role: Role, body: &str, is_meta: bool) -> Message {
        Message {
            role,
            content: vec![ContentBlock::Text {
                text: body.to_string(),
            }],
            is_meta,
        }
    }

    fn call(id: &str, name: &str, input: Value) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: id.to_string(),
                name: name.to_string(),
                input,
            }],
            is_meta: false,
        }
    }

    fn result(id: &str, content: &str, is_error: bool) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: id.to_string(),
                content: Value::String(content.to_string()),
                tool_use_result: None,
                is_error,
            }],
            is_meta: false,
        }
    }

    #[test]
    fn a_repeated_command_is_one_line_with_every_step() {
        // The measured loop: the same fetch reissued across rounds. The fold keeps only the newest
        // round; the ledger must still say that it already ran, and how many times.
        let messages = vec![
            text(Role::User, "read the issue, then fix it", false),
            call(
                "a",
                "Bash",
                serde_json::json!({"command": "curl -sS $GL/projects/13/issues/431"}),
            ),
            result("a", "{\"title\":\"...\"}", false),
            call(
                "b",
                "Write",
                serde_json::json!({"file_path": "/w/surface.rs", "content": "fn main() {}"}),
            ),
            result("b", "wrote", false),
            call(
                "c",
                "Bash",
                serde_json::json!({"command": "curl -sS $GL/projects/13/issues/431"}),
            ),
            result("c", "{\"title\":\"...\"}", false),
        ];
        let ledger = summary(&messages).expect("a turn that acted has a ledger");
        assert!(
            ledger.contains("steps 1, 3: Bash `curl -sS $GL/projects/13/issues/431` → ok (2 runs"),
            "{ledger}"
        );
        assert!(
            ledger.contains("step 2: Write `/w/surface.rs` → ok"),
            "{ledger}"
        );
        assert!(ledger.contains("This ledger is authoritative"), "{ledger}");
        assert!(ledger.contains("not from memory"), "{ledger}");
    }

    #[test]
    fn a_file_read_is_left_to_the_read_ledger() {
        let messages = vec![
            text(Role::User, "look", false),
            call(
                "r",
                "Read",
                serde_json::json!({"file_path": "/w/wire.rs", "offset": 1, "limit": 10}),
            ),
            result("r", "1\tfn a() {}", false),
            call(
                "c",
                "Bash",
                serde_json::json!({"command": "cat /w/wire.rs"}),
            ),
            result("c", "fn a() {}", false),
        ];
        assert!(summary(&messages).is_none());
    }

    #[test]
    fn a_failed_action_is_named_and_a_resultless_call_is_not() {
        let messages = vec![
            text(Role::User, "try", false),
            call("f", "Bash", serde_json::json!({"command": "cargo test"})),
            result("f", "error: no target", true),
            call("p", "Bash", serde_json::json!({"command": "cargo build"})),
        ];
        let ledger = summary(&messages).expect("the failed run is still an action");
        assert!(
            ledger.contains("step 1: Bash `cargo test` → failed"),
            "{ledger}"
        );
        assert!(
            !ledger.contains("cargo build"),
            "a call with no result has not run: {ledger}"
        );
    }

    #[test]
    fn actions_before_the_live_ask_are_not_this_turn() {
        let messages = vec![
            text(Role::User, "earlier turn", false),
            call("old", "Bash", serde_json::json!({"command": "git status"})),
            result("old", "clean", false),
            text(Role::Assistant, "ok", false),
            text(Role::User, "new turn", false),
            call("new", "Bash", serde_json::json!({"command": "git log -1"})),
            result("new", "abc123 subject", false),
        ];
        let ledger = summary(&messages).expect("the new turn acted");
        assert!(ledger.contains("git log -1"), "{ledger}");
        assert!(!ledger.contains("git status"), "{ledger}");
    }

    #[test]
    fn a_turn_with_no_actions_has_no_ledger() {
        let messages = vec![
            text(Role::User, "just answer", false),
            text(Role::Assistant, "hello", false),
        ];
        assert!(summary(&messages).is_none());
    }

    #[test]
    fn a_multiline_command_stays_one_line() {
        let messages = vec![
            text(Role::User, "run it", false),
            call(
                "h",
                "Bash",
                serde_json::json!({"command": "python3 - <<'PY'\nimport json\nprint(1)\nPY"}),
            ),
            result("h", "1", false),
        ];
        let ledger = summary(&messages).unwrap();
        assert!(
            ledger.contains("step 1: Bash `python3 - <<'PY' import json print(1) PY` → ok"),
            "{ledger}"
        );
    }
}
