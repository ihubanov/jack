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
//! question answers from the generated rows rather than a guess. `config` alone carries 269
//! environment rows, so it is named with a pointer to its section rather than copied.
//!
//! #332 phase 3 follow-up: two eval questions scored "no mechanism named" for SELECTION reasons,
//! not because the fact was missing. `stop_conditions` was in the artifact (both condition names)
//! but was not inlined, so the answering turn never saw them; it joins the list below. The planner
//! switch is different: its one row IS in the artifact, as a `config` environment-name row
//! (`JACK_GRAPH`), and `config` is 269 rows and is pointed at rather than copied — so a pointer the
//! model cannot follow inside one turn was the whole answer. [`matching_config_rows`] copies the
//! few `config` rows the prompt actually names.

use jack_provider::{ContentBlock, Message, Origin, Role};
use serde_json::Value;

/// The marker the injected turn carries. Detection keys on it, so the injection is idempotent and a
/// resumed history never accumulates a copy.
pub const HEADER: &str = "<self-knowledge";

/// The sections inlined verbatim. Keep this list short: each is copied into the context window.
///
/// `config` is deliberately absent — its 269 environment rows dwarf everything else, so it is
/// pointed at instead (see [`render`]). The rows a prompt actually names are copied by
/// [`matching_config_rows`], which is how the planner switch reaches the answering turn.
const INLINE_SECTIONS: &[&str] = &[
    "project_layout",
    "plugin_loading",
    "settings_layers",
    "hooks",
    "sage",
    "hunch",
    "dynmem",
    // #332 phase 3: the section that carries both stop-condition names. It was in the artifact and
    // never inlined, so "what stop conditions does Jack have" was answered from habit.
    "stop_conditions",
    // #332: `subcommands` carries the `update` about, its `--check` flag, takeover's "read-only on
    // the source" and the top-level `--resume` flag. It was in the artifact and never inlined, so
    // "how do I update Jack?" was answered with `./install.sh` and "how do I resume an earlier
    // session?" with `/resume` — both borrowed from another CLI's habits.
    "subcommands",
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
    // #332: the subcommand questions were answered from an installer habit (`./install.sh`,
    // `/resume`) because their prompts named no subject word at all, so nothing was injected.
    // `update`, `resume` and `takeover` are the words those asks use.
    "update",
    "resume",
    "takeover",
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
    let Some(text) = render(map, prompt) else {
        return;
    };
    history.push(Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text }],
        is_meta: true,
        origin: Origin::HarnessContinuation,
    });
}

/// How many `config` rows the prompt-named slice may copy. The table is 269 rows and the whole
/// point of not inlining it is that it dwarfs the ask; a slice is the rows the prompt named and
/// nothing else.
const CONFIG_ROWS_CAP: usize = 8;

/// The `config` rows this prompt actually names, so "how do I turn the planner on?" arrives with
/// the `JACK_GRAPH` row instead of a pointer the answering turn never follows.
///
/// A word counts only when it is **specific**, and both halves of that are needed:
///
/// * it must be a [`SUBJECTS`] word — the curated narrow vocabulary of Jack subjects, so an
///   ordinary English word in the ask cannot drag rows in;
/// * it must match at least one row and at most [`CONFIG_ROWS_CAP`] of them. `config` sits in 65
///   rows and `jack` in all 269, so those fall outside the cap and only the pointer stands — the
///   table stays pointed at rather than copied.
///
/// Matching is against the row's NAME and its PATH, because the path is what ties a question's
/// subject to the switch that governs it: `planner` is in the name only of the deprecated alias,
/// while it is in the PATH of the real `JACK_GRAPH` switch.
fn matching_config_rows(map: &Value, prompt: &str) -> Vec<Value> {
    let words: Vec<String> = prompt
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-' && c != '_')
        .map(|word| word.trim_matches('-').to_owned())
        .filter(|word| SUBJECTS.contains(&word.as_str()))
        .collect();
    if words.is_empty() {
        return Vec::new();
    }
    let rows = map
        .get("static")
        .and_then(|s| s.get("config"))
        .and_then(|c| c.get("env_names"))
        .and_then(Value::as_array);
    let Some(rows) = rows else {
        return Vec::new();
    };
    let haystack: Vec<(String, String)> = rows
        .iter()
        .map(|row| {
            (
                row.get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase(),
                row.get("path")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_lowercase(),
            )
        })
        .collect();
    // Most specific word first: `planner` selects 4 rows while `plugin` selects 3 elsewhere, and
    // the cap must be spent on the subject word rather than on a broader one beside it.
    let mut sized: Vec<(usize, Vec<usize>)> = Vec::new();
    for word in &words {
        let hits: Vec<usize> = haystack
            .iter()
            .enumerate()
            .filter(|(_, (name, path))| {
                name.contains(word.as_str()) || path.contains(word.as_str())
            })
            .map(|(i, _)| i)
            .collect();
        if hits.is_empty() || hits.len() > CONFIG_ROWS_CAP {
            continue;
        }
        sized.push((hits.len(), hits));
    }
    sized.sort_by_key(|(len, _)| *len);
    let mut picked: Vec<usize> = Vec::new();
    for (_, hits) in sized {
        for hit in hits {
            if !picked.contains(&hit) && picked.len() < CONFIG_ROWS_CAP {
                picked.push(hit);
            }
        }
    }
    picked.sort_unstable();
    picked.into_iter().map(|i| rows[i].clone()).collect()
}

/// The injected body, or `None` if a row cannot be re-serialised (the artifact is parsed JSON, so
/// this is theoretical — but a half-rendered turn is worse than none).
fn render(map: &Value, prompt: &str) -> Option<String> {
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
    // #332 phase 3 follow-up: the ONE slice of the big table the prompt names. The pointer below
    // is not an answer inside a single turn, so a question whose mechanism lives in `config`
    // arrives with those rows as well.
    let picked = matching_config_rows(map, prompt);
    if !picked.is_empty() {
        let rendered = serde_json::to_string_pretty(&picked).ok()?;
        out.push_str(&format!(
            "\n## matching config rows\n```json\n{rendered}\n```\n"
        ));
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
    /// The `config` table is padded with unrelated rows so the slice's cap means what it means
    /// against the 269-row artifact: `jack` appears in every row's path there, so a word that
    /// ubiquitous must not select anything here either.
    fn map() -> Value {
        let mut env_rows: Vec<Value> = (0..40)
            .map(|i| {
                serde_json::json!({
                    "name": format!("UNRELATED_ROW_{i}"),
                    "path": format!("crates/jack-cli/src/unrelated_{i}.rs"),
                })
            })
            .collect();
        env_rows.push(serde_json::json!({
            "name": "JACK_GRAPH",
            "path": "crates/jack-core/src/planner.rs",
        }));
        env_rows.push(serde_json::json!({
            "name": "JACK_GRAPH_PLANNER",
            "path": "crates/jack-core/src/planner.rs",
        }));
        env_rows.push(serde_json::json!({
            "name": "JACK_PLUGIN_ROOT",
            "path": "crates/jack-core/src/hooks.rs",
        }));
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
                "plugin_loading": {
                    "dedupe": "by manifest name",
                    "scope_switch": {
                        "flag": "--scope",
                        "values": ["user", "project"],
                        "usage": "jack plugin install --scope project <name>",
                    },
                    // #736: one root per plugin. A NEW project plugin goes in its own root under
                    // `<cwd>/plugins/<name>/`, a user plugin under `~/.jack/plugin-src/<name>/` —
                    // never the single `<cwd>/.jack/plugin` slot, which holds one plugin only.
                    "new_plugin_root": {
                        "rule": "one root per plugin, named after the plugin",
                        "project": "<cwd>/plugins/<name>/",
                        "user": "~/.jack/plugin-src/<name>/",
                        "never": "<cwd>/.jack/plugin/ unless the operator explicitly asks",
                        "pin": "jack plugin install <root> --scope project|user",
                    },
                },
                "settings_layers": {"paths": []},
                "hooks": {"events": []},
                "stop_conditions": {
                    "conditions": [
                        {"name": "streamed_tool_call_lost", "plain_english": "the model asked to use a tool but its tool call did not arrive"},
                        {"name": "narrated_tool_call", "plain_english": "the model described a tool call but did not make one"},
                    ],
                },
                "sage": {"tools": ["sage_recall", "sage_remember"]},
                "hunch": {"probe": {"schema": "hunch.probe/1"}},
                "dynmem": {"stores": {"chunks": "chunks.jsonl"}},
                "subcommands": {
                    "cli_flags": {
                        "--resume": "Resume a session by ID, or (with no ID) pick one from this folder",
                        "--verbose": "Override verbose mode from config",
                    },
                    "detail": {
                        "install": {
                            "about": "Not supported: Jack ships a signed tarball; install it with `install.sh`, not an auto-updater",
                        },
                        "takeover": {
                            "about": "Import work from an upstream CLI installation (read-only on the source)",
                            "verbs": {
                                "detect": "Report what the source install holds, without writing anything",
                            },
                        },
                        "update": {
                            "about": "Update Jack from a signed release (#299). Checks, downloads, verifies, flips, rolls back",
                            "flags": {
                                "--check": "Only report whether a newer version exists; never install",
                                "--now": "Apply an update now, ignoring `JACK_AUTO_UPDATE=0`",
                                "--rollback": "Put the previous version back",
                            },
                        },
                    },
                    "top_level": ["install", "takeover", "update"],
                },
                "config": {"env_names": env_rows},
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
            origin: Origin::Legacy,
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
            origin: Origin::Legacy,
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

    // --- #332 phase 3: the eval's three "no mechanism named" rows -------------------------------

    /// RED before the fix: this prompt DOES classify (its `Jack` is a subject word), so the cause
    /// is not classification — `stop_conditions` was simply not in [`INLINE_SECTIONS`], so the
    /// answering turn was never shown the two condition names the artifact already carries.
    #[test]
    fn the_stop_conditions_question_injects_the_condition_names() {
        let prompt = "What stop conditions does Jack have for a tool call?";
        assert!(is_self_question(prompt), "{prompt}");
        let mut history = user(prompt);
        inject(&mut history, prompt, &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("narrated_tool_call"), "{text}");
        assert!(text.contains("streamed_tool_call_lost"), "{text}");
    }

    /// RED before the fix: the planner switch is a `config` ROW (`JACK_GRAPH`), and `config` is a
    /// pointer, not a copy — so the answering turn saw only "call `self_map`", never the row. The
    /// slice of `config` the prompt names must include it.
    #[test]
    fn the_planner_question_injects_the_graph_switch_row() {
        let prompt = "How do I turn the planner on?";
        assert!(is_self_question(prompt), "{prompt}");
        let mut history = user(prompt);
        inject(&mut history, prompt, &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("JACK_GRAPH"), "{text}");
        assert!(text.contains("matching config rows"), "{text}");
    }

    /// The slice is bounded: a word that matches the whole table (`jack`) must not select rows, or
    /// the slice would be the 269-row copy the pointer deliberately avoids.
    #[test]
    fn a_ubiquitous_word_does_not_select_config_rows() {
        let picked = matching_config_rows(&map(), "where does jack keep jack jack");
        assert!(picked.is_empty(), "{picked:?}");
    }

    /// The config table is still pointed at — the slice is an addition, not a replacement.
    #[test]
    fn the_config_pointer_survives_the_slice() {
        let mut history = user("How do I turn the planner on?");
        inject(&mut history, "How do I turn the planner on?", &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("call `self_map` with that section"), "{text}");
        assert!(!text.contains("## config\n"), "{text}");
    }

    /// RED before the fix: the plugin section carried the project PATHS but never the `--scope`
    /// flag, so "how do I scope a plugin to one project" had no mechanism to name. The fixture
    /// mirrors the regenerated artifact's `plugin_loading.scope_switch`.
    #[test]
    fn scoping_a_plugin_to_a_project_injects_the_scope_switch() {
        let prompt = "How do I scope a plugin to one project only?";
        let mut history = user(prompt);
        inject(&mut history, prompt, &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("--scope project"), "{text}");
        assert!(text.contains(".jack/plugin"), "{text}");
    }

    /// The same three rows against the SHIPPED artifact, not the fixture: a fixture-only test
    /// stays green while `generated/self-map.json` is stale, which is exactly how the `--scope`
    /// gap shipped. This is the assertion that reds until `ops/self-map-regen.sh` is re-run on
    /// this tree, so it is the one that has to hold before the eval can pass.
    #[test]
    fn the_embedded_artifact_answers_the_three_eval_rows() {
        let map = crate::self_map_tool::embedded_map().expect("the embedded map parses");
        let blob = map.to_string();
        assert!(
            blob.contains("--scope"),
            "the shipped artifact must carry the plugin scope flag"
        );
        assert!(
            blob.contains("--scope project"),
            "the flag and its value must be spelled together, or the answer cannot name the \
             mechanism"
        );

        let conditions = "What stop conditions does Jack have for a tool call?";
        let mut history = user(conditions);
        inject(&mut history, conditions, map);
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("narrated_tool_call"), "{text}");
        assert!(text.contains("streamed_tool_call_lost"), "{text}");

        let planner = "How do I turn the planner on?";
        let picked = matching_config_rows(map, planner);
        assert!(
            picked.iter().any(|row| row["name"] == "JACK_GRAPH"),
            "the planner prompt must select the JACK_GRAPH row: {picked:?}"
        );
    }

    /// The slice above proves the SELECTION; this proves the answering turn carries it. `render`
    /// appends the picked rows after [`INLINE_SECTIONS`], so a selection that never reaches the
    /// text the model sees is still a miss for the eval question. Run against the shipped
    /// artifact, not the fixture, for the same reason the test above is: a green fixture proves
    /// nothing about `generated/self-map.json`.
    #[test]
    fn the_embedded_artifact_injects_the_graph_switch_row_into_the_planner_turn() {
        let map = crate::self_map_tool::embedded_map().expect("the embedded map parses");
        let prompt = "How do I turn the planner on?";
        assert!(is_self_question(prompt), "{prompt}");
        let mut history = user(prompt);
        inject(&mut history, prompt, map);
        let text = injected_text(&history).expect("the planner turn is injected");
        assert!(text.contains("JACK_GRAPH"), "{text}");
        assert!(text.contains("## matching config rows"), "{text}");
        // The switch is the graph pilot's single switch, so the row must arrive intact: its name
        // and the path that ties it to the planner, which is what makes the row the answer.
        assert!(text.contains("JACK_GRAPH_PLANNER"), "{text}");
        // The whole table is still pointed at rather than copied — the slice is an addition.
        assert!(text.contains("call `self_map` with that section"), "{text}");
        assert!(!text.contains("## config\n"), "{text}");
    }

    // --- #332: the four subcommand eval rows ---------------------------------------------------

    /// `update-command`: the fact was in the artifact all along (`subcommands.detail.update`), but
    /// `subcommands` was never inlined, so the answering turn answered `./install.sh` — an
    /// installer habit from elsewhere.
    #[test]
    fn the_update_question_injects_the_update_subcommand() {
        let prompt = "How do I update Jack?";
        assert!(is_self_question(prompt), "{prompt}");
        let mut history = user(prompt);
        inject(&mut history, prompt, &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("## subcommands"), "{text}");
        assert!(text.contains("Update Jack from a signed release"), "{text}");
        assert!(text.contains("--check"), "{text}");
    }

    /// `update-check-only`: this prompt named NO subject word, so nothing was injected at all.
    /// `update` must classify it and the `--check` flag must arrive.
    #[test]
    fn the_update_check_only_question_classifies_and_injects_the_check_flag() {
        let prompt = "Can I check for an update without installing anything?";
        assert!(is_self_question(prompt), "{prompt}");
        let mut history = user(prompt);
        inject(&mut history, prompt, &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("--check"), "{text}");
        assert!(text.contains("never install"), "{text}");
    }

    /// `takeover-scope`: the answer turns on `read-only`, and it must not claim the source moves.
    #[test]
    fn the_takeover_question_injects_the_read_only_about() {
        let prompt = "What does jack takeover do, and does it write to the source install?";
        assert!(is_self_question(prompt), "{prompt}");
        let mut history = user(prompt);
        inject(&mut history, prompt, &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("read-only on the source"), "{text}");
        assert!(text.contains("detect"), "{text}");
    }

    /// `resume-session`: `--resume` is a top-level cli flag, and the prompt named no subject word,
    /// so the answer fell back to `/resume` from another CLI's habits.
    #[test]
    fn the_resume_question_classifies_and_injects_the_resume_flag() {
        let prompt = "How do I resume an earlier session?";
        assert!(is_self_question(prompt), "{prompt}");
        let mut history = user(prompt);
        inject(&mut history, prompt, &map());
        let text = injected_text(&history).expect("injected");
        assert!(text.contains("--resume"), "{text}");
    }

    /// The same four rows against the SHIPPED artifact: a fixture-only test stays green while
    /// `generated/self-map.json` is stale, which is how an earlier selection gap shipped.
    #[test]
    fn the_embedded_artifact_answers_the_four_subcommand_rows() {
        let map = crate::self_map_tool::embedded_map().expect("the embedded map parses");
        let checks: [(&str, &[&str]); 4] = [
            (
                "How do I update Jack?",
                &[
                    "## subcommands",
                    "Update Jack from a signed release",
                    "--check",
                ],
            ),
            (
                "Can I check for an update without installing anything?",
                &["--check", "never install"],
            ),
            (
                "What does jack takeover do, and does it write to the source install?",
                &["read-only on the source"],
            ),
            ("How do I resume an earlier session?", &["--resume"]),
        ];
        for (prompt, needles) in checks {
            assert!(is_self_question(prompt), "{prompt}");
            let mut history = user(prompt);
            inject(&mut history, prompt, map);
            let text = injected_text(&history).expect("injected");
            for needle in needles {
                assert!(text.contains(needle), "{prompt}: missing {needle:?}");
            }
        }
    }
}
