//! **#332 phase 2 — the self-map rows precede the answer, gated on the prompt.**
//!
//! The static `self_truth` rule tells a session to answer Jack-questions from the self-map. That is
//! only useful if the rows arrive before the model composes an answer: a rule to consult a tool is
//! one round too late for the first sentence, and the reported failure was exactly a confident
//! wrong first answer.
//!
//! So when a prompt is **about Jack itself** — its config, settings, plugins, hooks, flags, memory,
//! planner — the matching sections are injected as one meta `<system-reminder>` turn ahead of the
//! ask. The classifier is deliberately narrow and word-based: a false positive costs a few hundred
//! bytes of true harness context, while a false negative reproduces the bug.
//!
//! **Only rows that are cheap and stable are inlined.** `project_layout`, `plugin_loading`,
//! `settings_layers` and `hooks` are the four whose wrongness was reported; phase 4 (#332) adds
//! `sage`, `hunch` and `dynmem`, each the same size class as `plugin_loading`/`hooks`, so a memory
//! question answers from the generated rows rather than a guess. `config` alone carries 600+
//! environment rows, so it is named with a pointer to its section rather than copied.

use jack_provider::{ContentBlock, Message, Role};
use serde_json::Value;

/// The marker the injected turn carries. Detection keys on it, so the injection is idempotent and a
/// resumed history never accumulates a copy.
pub const HEADER: &str = "<self-knowledge";

/// The sections inlined verbatim. Keep this list short: each is copied into the context window.
///
/// `config` is deliberately absent — its 600+ environment rows dwarf everything else, so it is
/// pointed at instead (see [`render`]).
const INLINE_SECTIONS: &[&str] = &[
    "project_layout",
    "plugin_loading",
    "settings_layers",
    "hooks",
    "sage",
    "hunch",
    "dynmem",
];

/// Subject words that make a prompt a question about Jack itself.
///
/// Matched case-insensitively as whole words. Chosen from the reported failures, the issue's
/// own list (config, plugins, settings, hooks, flags, memory, planner) and the phase-4 memory
/// subjects (sage, hunch, dynmem); ordinary programming vocabulary ("plugin", "memory") is
/// included on purpose, because a session asked about those in *Jack's* sense is exactly the case
/// that went wrong.
const SUBJECTS: &[&str] = &[
    "plugin",
    "plugins",
    "settings",
    "setting",
    "config",
    "configuration",
    "hook",
    "hooks",
    "flag",
    "flags",
    "memory",
    "sage",
    "hunch",
    "dynmem",
    "planner",
    "plan",
    "skill",
    "skills",
    "agent",
    "agents",
    "subagent",
    "subagents",
    "mcp",
    "permission",
    "permissions",
    "trust",
    "sandbox",
    "marketplace",
    "slash",
    "self-map",
    "self_map",
    "selfmap",
    "jack",
];

/// Whether `prompt` is a question **about Jack itself**.
///
/// A bare subject word can appear in any sentence ("a memory leak"), so the caller passes the
/// result of this to [`inject`] unchanged — a wrong guess injects true context and costs little.
#[must_use]
pub fn is_self_question(prompt: &str) -> bool {
    let lowered = prompt.to_lowercase();
    // `-` and `_` stay INSIDE a word, so `self-map` and `self_map` survive whole; leading dashes
    // are then trimmed off each word's edges, so a `--flag` spelling reduces to `flag` as well. No
    // question mark is required: "scope a plugin to one project" is an imperative about Jack, and
    // is the exact case the issue names.
    lowered
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .map(|word| word.trim_matches('-'))
        .filter(|word| !word.is_empty())
        .any(|word| SUBJECTS.contains(&word))
}

/// Whether `message` is an already-injected self-knowledge turn.
#[must_use]
pub fn is_self_knowledge(message: &Message) -> bool {
    message.is_meta
        && message.content.iter().any(|block| match block {
            ContentBlock::Text { text } => text.contains(HEADER),
            _ => false,
        })
}

/// Append the matching rows before the ask, once per session.
///
/// `map` is the embedded artifact [`INLINE_SECTIONS`] names rows in. A section missing from it is
/// skipped rather than failing — the artifact is compiled in, so a missing row is a build problem,
/// not a reason to lose the rest.
pub fn inject(history: &mut Vec<Message>, prompt: &str, map: &Value) {
    if !is_self_question(prompt) {
        return;
    }
    // One per session: the rows do not change mid-session, and re-injecting per turn would bury
    // the ask under context.
    if history.iter().any(is_self_knowledge) {
        return;
    }
    let Some(text) = render(map) else {
        return;
    };
    history.push(Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text }],
        is_meta: true,
    });
}

/// The injected body, or `None` if a row cannot be re-serialised (the artifact is parsed JSON, so
/// this is theoretical — but a half-rendered turn is worse than none).
fn render(map: &Value) -> Option<String> {
    let mut out = String::new();
    out.push_str(&format!(
        "{HEADER} — the prompt is about Jack itself. These rows are copied from the generated \
         self-map; `self_map` fetches any other section verbatim.\n"
    ));
    for name in INLINE_SECTIONS {
        let Some(data) = map.get("static").and_then(|s| s.get(name)) else {
            continue;
        };
        let rendered = serde_json::to_string_pretty(data).ok()?;
        out.push_str(&format!("\n## {name}\n```json\n{rendered}\n```\n"));
    }
    // Named, not copied: the environment table is large enough to swamp the ask.
    out.push_str(
        "\nAlso relevant, fetched rather than copied here: `config` (environment names, the \
         config home, the layer paths) — call `self_map` with that section.\n",
    );
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jack_provider::{ContentBlock, Message, Role};

    /// The real shape: a `directories` list with the project plugin root, as the artifact carries
    /// it. The `.jack/plugin` path is what the scoping test asserts on, so it must be present here.
    fn map() -> Value {
        serde_json::json!({
            "schema": 1,
            "static": {
                "project_layout": {
                    "root": "<cwd>/.jack",
                    "tier": ".jack",
                    "directories": [
                        {"kind": "plugin root", "path": "<cwd>/.jack/plugin"},
                        {"kind": "project plugin store", "path": "<cwd>/.jack/plugins"},
                    ],
                },
                "plugin_loading": {"dedupe": "by manifest name"},
                "settings_layers": {"paths": []},
                "hooks": {"events": []},
                "sage": {"tools": ["sage_recall", "sage_remember"]},
                "hunch": {"probe": {"schema": "hunch.probe/1"}},
                "dynmem": {"stores": {"chunks": "chunks.jsonl"}},
                "config": {"env_names": ["A", "B", "C"]},
            }
        })
    }

    fn user(prompt: &str) -> Vec<Message> {
        vec![Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: prompt.to_string(),
            }],
            is_meta: false,
        }]
    }

    fn injected_text(history: &[Message]) -> Option<String> {
        history.iter().find(|m| is_self_knowledge(m)).map(|m| {
            m.content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<String>()
        })
    }

    /// **The issue's own test.** Scoping a plugin to one project is a Jack question, so the
    /// `.jack/plugin` rows must be in context before the model answers.
    #[test]
    fn scoping_a_plugin_to_a_project_injects_the_plugin_rows() {
        let mut history = user("how do I scope a plugin to one project?");
        inject(
            &mut history,
            "how do I scope a plugin to one project?",
            &map(),
        );
        let text = injected_text(&history).expect("injected");
        assert!(text.contains(".jack/plugin"), "{text}");
        assert!(text.contains("## project_layout"), "{text}");
    }

    /// Every subject word in the issue's list makes a prompt a Jack question.
    #[test]
    fn the_issue_subjects_all_classify() {
        for prompt in [
            "what settings layers exist?",
            "which hook events fire?",
            "what does the --flag do",
            "where is memory kept",
            "what is the planner",
            "how do plugins load",
            "what is the config home",
            "where does the sage node run",
            "what does the hunch judge decide",
            "where is the dynmem store",
        ] {
            assert!(is_self_question(prompt), "{prompt}");
        }
    }

    /// Phase 4 (#332): a memory question inlines the three generated memory sections, so the
    /// eval's sage/hunch/dynmem rows can be answered from the map rather than a guess.
    #[test]
    fn a_memory_question_injects_the_phase4_sections() {
        let mut history = user("where does the dynmem store keep chunks?");
        inject(
            &mut history,
            "where does the dynmem store keep chunks?",
            &map(),
        );
        let text = injected_text(&history).expect("injected");
        for section in ["sage", "hunch", "dynmem"] {
            assert!(text.contains(&format!("## {section}")), "{text}");
        }
        assert!(text.contains("sage_recall"), "{text}");
        assert!(text.contains("chunks.jsonl"), "{text}");
    }

    /// An ordinary programming turn is left alone — no bytes, no meta turn.
    #[test]
    fn an_unrelated_prompt_injects_nothing() {
        let mut history = user("rename this variable to snake case");
        inject(&mut history, "rename this variable to snake case", &map());
        assert_eq!(history.len(), 1);
        assert!(injected_text(&history).is_none());
    }

    /// The big environment table is pointed at, never copied.
    #[test]
    fn config_is_pointed_at_not_inlined() {
        let mut history = user("where is the config home?");
        inject(&mut history, "where is the config home?", &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("call `self_map` with that section"), "{text}");
        assert!(!text.contains("## config"), "{text}");
    }

    /// Idempotent: a second turn on the same session adds no second copy.
    #[test]
    fn a_second_self_question_does_not_inject_again() {
        let mut history = user("what settings layers exist?");
        inject(&mut history, "what settings layers exist?", &map());
        let after_first = history.len();
        history.push(Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "and the plugin dirs?".to_string(),
            }],
            is_meta: false,
        });
        inject(&mut history, "and the plugin dirs?", &map());
        assert_eq!(history.len(), after_first + 1);
    }

    /// A section absent from the artifact is skipped; the rest still renders.
    #[test]
    fn a_missing_section_is_skipped_not_fatal() {
        let mut partial = map();
        partial["static"]
            .as_object_mut()
            .expect("object")
            .remove("hooks");
        let mut history = user("which hook events fire?");
        inject(&mut history, "which hook events fire?", &partial);
        let text = injected_text(&history).expect("injected");
        assert!(!text.contains("## hooks"), "{text}");
        assert!(text.contains("## project_layout"), "{text}");
    }
}
