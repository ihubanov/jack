//! #170: the **resumed working-set** block.
//!
//! A `jack --resume` of a large session folds its history into a recalled-memory attachment, and
//! the two ledgers that survive a fold (`read_ledger`, `progress_ledger`) are both scoped to the
//! **live turn** — they start at `live_ask_index`, which on the first post-resume turn IS the
//! restored transcript's last ask. So on that turn there is no ledger at all, and the request's
//! only statement about what the session was doing is whatever SAGE recall happens to return. The
//! measured result (2026-12-11, ~9 MB / ~6,420 messages) is a model that re-derives its own state
//! from scratch — and wrongly: it did not invoke the read-only helper agent built for exactly the
//! status report it was asked for, improvised a `ps`/`ls`/`ssh` sweep, and mis-reported.
//!
//! This module answers that one turn. It rebuilds, from the **whole restored history**, the
//! working-set the fold dropped: the objective the session was on, the skills and agent types it
//! actually invoked, the files it was operating on, and the commands it was running. The block is
//! emitted on the FIRST request of the first post-resume turn and never again — a later turn's
//! ledgers already cover its own work, and repeating the block would push live context down.
//!
//! It is deliberately the transcript's own record, not a summary written by a model: every line
//! here is something the session really did, so it cannot drift from the conversation it names.

use jack_provider::{ContentBlock, Message, Role};
use serde_json::Value;

use crate::read_ledger;

/// How many of the session's most recent asks name its objective.
const MAX_OBJECTIVES: usize = 3;

/// How much of one objective line is quoted.
const OBJECTIVE_CHARS: usize = 400;

/// Bounds on the named skills and agent types.
const MAX_SKILLS: usize = 12;
const MAX_AGENTS: usize = 8;

/// Bounds on the files and commands.
const MAX_FILES: usize = 20;
const MAX_COMMANDS: usize = 12;

/// How much of a command is quoted.
const ARG_CHARS: usize = 160;

/// The working-set block for a restored history, or `None` when the history records nothing.
pub(crate) fn message(history: &[Message]) -> Option<Message> {
    let text = summary(history)?;
    Some(Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text }],
        is_meta: true,
    })
}

/// Render the block. Public-in-crate so the request assembler's tests can assert it directly.
pub(crate) fn summary(history: &[Message]) -> Option<String> {
    let mut objectives: Vec<String> = Vec::new();
    let mut skills: Vec<String> = Vec::new();
    let mut agents: Vec<String> = Vec::new();
    let mut files: Vec<String> = Vec::new();
    let mut commands: Vec<String> = Vec::new();

    // Newest first: the tail is what the session was on, and every list is capped from that end.
    for message in history.iter().rev() {
        if message.role == Role::User && !message.is_meta {
            let text = message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            let text = text.trim();
            // An injected nudge is the harness's words, not the operator's ask (#846).
            if !text.is_empty() && objectives.len() < MAX_OBJECTIVES {
                push_unique(
                    &mut objectives,
                    read_ledger::truncate_chars(text, OBJECTIVE_CHARS),
                );
            }
        }
        for block in &message.content {
            let ContentBlock::ToolUse { name, input, .. } = block else {
                continue;
            };
            if is_skill_tool(name) {
                if let Some(skill) = arg_str(input, "name") {
                    push_unique(&mut skills, skill);
                }
                continue;
            }
            if is_agent_tool(name) {
                // An omitted `subagent_type` is a fork, which is its own fact worth naming.
                let kind = arg_str(input, "subagent_type").unwrap_or_else(|| "fork".to_string());
                push_unique(&mut agents, kind);
                continue;
            }
            if read_ledger::is_read_tool(name) || read_ledger::is_write_tool(name) {
                if let Some(path) = read_ledger::path_of(input) {
                    push_unique(&mut files, path);
                }
                continue;
            }
            if is_shell_tool(name) {
                if let Some(command) = arg_str(input, "command").or_else(|| arg_str(input, "cmd")) {
                    let first = command.lines().next().unwrap_or("").trim();
                    if !first.is_empty() {
                        push_unique(&mut commands, read_ledger::truncate_chars(first, ARG_CHARS));
                    }
                }
            }
        }
    }

    if objectives.is_empty() && skills.is_empty() && agents.is_empty() && files.is_empty() {
        return None;
    }

    let mut out = String::from(
        "<working-set>\n\
         This session was RESUMED. The turns below are already folded out of the conversation, so \
         here — rebuilt from the transcript — is what the session was actually doing, and the \
         tooling it was doing it with. Continue from this; do not re-derive it. In particular, \
         invoke the skills and agent types named here rather than improvising a substitute.\n",
    );
    if !objectives.is_empty() {
        out.push_str("\nObjective, most recent first:\n");
        for objective in &objectives {
            out.push_str("- ");
            out.push_str(objective);
            out.push('\n');
        }
    }
    if !skills.is_empty() {
        out.push_str("\nSkills this session loads (call `Skill` by these names):\n");
        out.push_str(&crate::working_set::render_list(&skills, MAX_SKILLS));
    }
    if !agents.is_empty() {
        out.push_str("\nAgent types this session spawns (call `Agent` with these):\n");
        out.push_str(&crate::working_set::render_list(&agents, MAX_AGENTS));
    }
    if !files.is_empty() {
        out.push_str("\nFiles it was operating on:\n");
        out.push_str(&crate::working_set::render_list(&files, MAX_FILES));
    }
    if !commands.is_empty() {
        out.push_str("\nCommands it was running:\n");
        out.push_str(&crate::working_set::render_list(&commands, MAX_COMMANDS));
    }
    out.push_str("</working-set>");
    Some(out)
}

/// Render `items` as `- item` lines, at most `cap` of them, plus an overflow line.
fn render_list(items: &[String], cap: usize) -> String {
    let mut out = String::new();
    for item in items.iter().take(cap) {
        out.push_str("- ");
        out.push_str(item);
        out.push('\n');
    }
    if items.len() > cap {
        out.push_str(&format!("- (+{} more)\n", items.len() - cap));
    }
    out
}

/// Append `value` unless it is already present — the lists read newest-first, so a repeat is the
/// same fact and not a second one.
fn push_unique(items: &mut Vec<String>, value: String) {
    if !items.iter().any(|item| item == &value) {
        items.push(value);
    }
}

/// A trimmed string argument.
fn arg_str(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

/// The skill-loading tool (named for its roster in the request, not this module's business).
fn is_skill_tool(name: &str) -> bool {
    name == "Skill"
}

/// The sub-agent spawn tool.
fn is_agent_tool(name: &str) -> bool {
    matches!(name, "Agent" | "Task")
}

/// A shell tool whose `command` is the work.
fn is_shell_tool(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "bash" | "shell" | "sh" | "exec" | "run_command"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::ContentBlock;
    use serde_json::json;

    fn ask(text: &str, meta: bool) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: text.to_string(),
            }],
            is_meta: meta,
        }
    }

    fn call(name: &str, input: Value) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "t1".to_string(),
                name: name.to_string(),
                input,
            }],
            is_meta: false,
        }
    }

    fn restored() -> Vec<Message> {
        vec![
            ask("check the fleet, then report status", false),
            call("Skill", json!({ "name": "jack-fleet-ops" })),
            call(
                "Read",
                json!({ "file_path": "crates/jack-core/src/agent.rs" }),
            ),
            call("Bash", json!({ "command": "ssh example-host uptime" })),
            ask("fleet check", false),
            ask("harness words", true),
        ]
    }

    #[test]
    fn the_block_names_the_objective_and_the_tooling_it_used() {
        let text = summary(&restored()).expect("a populated history yields a block");
        assert!(
            text.contains("check the fleet, then report status"),
            "{text}"
        );
        assert!(text.contains("jack-fleet-ops"), "{text}");
        assert!(text.contains("crates/jack-core/src/agent.rs"), "{text}");
        assert!(text.contains("ssh example-host uptime"), "{text}");
        assert!(text.contains("call `Skill` by these names"), "{text}");
    }

    #[test]
    fn an_injected_nudge_is_not_an_objective() {
        let text = summary(&restored()).expect("block");
        assert!(!text.contains("harness words"), "{text}");
    }

    #[test]
    fn an_empty_history_yields_no_block() {
        assert!(summary(&[]).is_none());
    }

    #[test]
    fn the_lists_are_capped_and_deduped() {
        let mut history = vec![ask("go", false)];
        for n in 0..(MAX_SKILLS + 5) {
            history.push(call("Skill", json!({ "name": format!("skill-{n}") })));
        }
        // A repeated invocation is one fact, not two lines.
        history.push(call("Skill", json!({ "name": "skill-0" })));
        let text = summary(&history).expect("block");
        assert_eq!(
            text.matches("skill-0").count(),
            1,
            "the repeat is deduped: {text}"
        );
        assert!(text.contains("(+5 more)"), "{text}");
    }

    #[test]
    fn an_agent_without_a_type_is_named_a_fork() {
        let history = vec![ask("go", false), call("Agent", json!({ "prompt": "x" }))];
        let text = summary(&history).expect("block");
        assert!(text.contains("- fork"), "{text}");
    }
}
