//! The `AskUserQuestion` tool — put a structured question in front of the human (#431).
//!
//! ## Observed contract
//!
//! The model-facing shape (name `AskUserQuestion`, `description`, `input_schema`) is the captured
//! `tools` entry in `conformance/fixtures/tools/tools.json` (authoritative) — the description is
//! embedded verbatim from that fixture (`descriptions/AskUserQuestion.txt`), so the definition Jack
//! advertises matches the pinned one. The schema has exactly one required property, `questions`: an
//! array of 1–4 objects, each carrying `question`, `header`, `options` (2–4 of
//! `{label, description, preview?}`) and `multiSelect`. `answers`, `annotations` and `metadata` are
//! declared but **not model-supplied** — the harness fills them — so this tool validates and reads
//! only what the model writes.
//!
//! ## Behavior
//!
//! The strings below are Jack's contract with the model: the answer string, the decline notice and
//! the refusal shape. They are recorded with their provenance in
//! `docs/provenance/tools/431-ask-user-question.md`.
//!
//! **Non-interactive (`-p` / headless) refuses, clearly.** With nobody to ask, Jack answers the
//! call with an error result (`is_error: true`) that carries no answer, and the contracted refusal
//! text is the bare `Answer questions?`. Jack keeps that *shape* — an error result, no answer, and
//! emphatically no invented choice — and writes the message in its own words so it names why the
//! run cannot ask. That is deliberately **not** [`crate::Outcome::Denied`]: the permission layer
//! refused nothing here — the request simply cannot be served — which is what `Outcome::Error`
//! means.
//!
//! **Interactive answers with the contracted string.** One question answers
//! `User has answered your questions: "Which colour should the banner be?"="Red". You can now
//! continue with the user's answers in mind.`; two questions answer one `"<q>"="<a>"` pair each,
//! comma separated in order; a `multiSelect` answer joins its labels with `", "` inside its single
//! quoted value. Esc is not a silent drop — Jack reports `User declined to answer questions` and
//! ends the turn — so Jack answers its own model with a clear refusal rather than leaving the call
//! outstanding.
//!
//! ## The seam
//!
//! A tool cannot reach a terminal. `jack-tools` therefore defines [`Asker`] — one async method that
//! hands the questions to whatever can draw them and returns the human's answer — and
//! [`crate::ToolContext::interviewer`] carries it exactly the way
//! [`crate::ToolContext::output`] carries the live output sink: an interaction seam the *caller*
//! wires, `None` everywhere else. `jack-cli` implements it over its driver loop (the channel +
//! oneshot bridge it already uses for `Decision::Ask`), so the crate dependency stays one-way and a
//! `Tool` stays testable in isolation.
//!
//! ## Not reproduced (no contract for the model)
//!
//! The `preview` side-by-side layout, the injected `Chat about this` row, `ctrl+g to edit in VS
//! Code`, and the analytics-only `metadata.source` are RENDERING decisions: this tool validates
//! `preview` (it is a declared field) and passes it through to the asker, and otherwise ignores
//! them. `answers`/`annotations` are harness output, so a model that supplies them changes nothing.

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/AskUserQuestion.txt");

/// One of a question's choices, as the model declared it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    /// The display text the human picks (`label`).
    pub label: String,
    /// What choosing it means (`description`).
    pub description: String,
    /// Optional preview body for a single-select question (`preview`).
    pub preview: Option<String>,
}

/// One question to put to the human.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    /// The complete question text (`question`).
    pub question: String,
    /// The short chip label (`header`).
    pub header: String,
    /// The available choices, 2–4 of them (`options`).
    pub options: Vec<Choice>,
    /// Whether more than one choice may be selected (`multiSelect`).
    pub multi_select: bool,
}

/// The human's answer: the questions in order, each with the label(s) chosen for it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Answer {
    /// One `(question, chosen labels)` pair per question, in the order asked.
    pub selections: Vec<(String, Vec<String>)>,
    /// #899: the human picked `Chat about this` instead of choosing. `selections` is then empty
    /// and the model is told to discuss rather than read an answer; the caller also ends the turn,
    /// because a discussion is the human's turn to speak.
    pub discuss: bool,
}

impl Answer {
    /// Render the model-facing string for these answers.
    ///
    /// The wire shape: a leading sentence, one
    /// `"<question>"="<label1, label2>"` pair per question joined by `", "`, then the trailer.
    #[must_use]
    pub fn to_wire_string(&self) -> String {
        let pairs = self
            .selections
            .iter()
            .map(|(question, labels)| format!("\"{question}\"=\"{}\"", labels.join(", ")))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "User has answered your questions: {pairs}. You can now continue with the user's \
             answers in mind."
        )
    }
}

/// The interaction seam: whoever can draw the questions and collect the human's answer.
///
/// `jack-tools` cannot depend on a UI crate, so this trait is the whole contract between the tool
/// and the session that can actually ask. `jack-cli` implements it over its driver loop;
/// [`ToolContext::interviewer`] is `None` everywhere else (`-p`, tests, a child without a
/// terminal), which is exactly when the tool refuses.
#[async_trait]
pub trait Asker: Send + Sync {
    /// Ask `questions` and return the human's answers, or `None` when they declined.
    ///
    /// `None` is the Esc path — the human saw the question and chose not to answer — and the tool
    /// reports that to the model as a refusal. An asker that cannot reach a human at all should
    /// never be installed; its absence is [`ToolContext::interviewer`] being `None`.
    async fn ask(&self, questions: Vec<Question>) -> Option<Answer>;
}

/// The shared handle a [`ToolContext`] carries — `Arc` because an asker outlives any one call and
/// the context is cloned per invocation.
pub type Interviewer = std::sync::Arc<dyn Asker>;

/// The `AskUserQuestion` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct AskUserQuestion;

impl AskUserQuestion {
    /// A new `AskUserQuestion` tool. It holds no state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// A required, non-empty string field of `value`.
fn required_str(value: &Value, what: &str) -> Result<String, String> {
    value
        .get(what)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("`{what}` is required and must be a non-empty string"))
}

/// Validate and lift the model's `questions` array.
///
/// The published schema is the contract, but the model is not trusted to honour it, so this is the
/// one place the array is checked: 1–4 questions, each with non-empty `question`/`header` and 2–4
/// options carrying non-empty `label`/`description`. Anything else is a correctable tool error.
fn parse_questions(input: &Value) -> Result<Vec<Question>, String> {
    let questions = input
        .get("questions")
        .and_then(Value::as_array)
        .ok_or_else(|| "`questions` is required and must be an array".to_string())?;
    if questions.is_empty() || questions.len() > 4 {
        return Err(format!(
            "`questions` must carry 1 to 4 entries (got {})",
            questions.len()
        ));
    }
    let mut out = Vec::with_capacity(questions.len());
    for (i, entry) in questions.iter().enumerate() {
        let at = |field: &str| format!("questions[{i}].{field}");
        let question =
            required_str(entry, "question").map_err(|e| format!("questions[{i}].{e}"))?;
        let header = required_str(entry, "header").map_err(|e| format!("questions[{i}].{e}"))?;
        let options = entry
            .get("options")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("{} is required and must be an array", at("options")))?;
        if options.len() < 2 || options.len() > 4 {
            return Err(format!(
                "{} must carry 2 to 4 entries (got {})",
                at("options"),
                options.len()
            ));
        }
        let mut choices = Vec::with_capacity(options.len());
        for (j, option) in options.iter().enumerate() {
            let label = required_str(option, "label").map_err(|_| {
                format!(
                    "{}[{j}].label is required and must be non-empty",
                    at("options")
                )
            })?;
            let description = required_str(option, "description").map_err(|_| {
                format!(
                    "{}[{j}].description is required and must be non-empty",
                    at("options")
                )
            })?;
            choices.push(Choice {
                label,
                description,
                preview: option
                    .get("preview")
                    .and_then(Value::as_str)
                    .map(str::to_string),
            });
        }
        out.push(Question {
            question,
            header,
            options: choices,
            // The pinned schema requires `multiSelect` but gives it a `false` default; a model
            // that omits it means single-select, so absence is read that way.
            multi_select: entry
                .get("multiSelect")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        });
    }
    Ok(out)
}

#[async_trait]
impl Tool for AskUserQuestion {
    fn name(&self) -> &str {
        "AskUserQuestion"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "properties": {
                "annotations": {
                    "type": "object",
                    "description": "Optional per-question annotations from the user (e.g., notes on preview selections). Keyed by question text.",
                    "propertyNames": {"type": "string"},
                    "additionalProperties": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "notes": {
                                "type": "string",
                                "description": "Free-text notes the user added to their selection."
                            },
                            "preview": {
                                "type": "string",
                                "description": "The preview content of the selected option, if the question used previews."
                            }
                        }
                    }
                },
                "answers": {
                    "type": "object",
                    "description": "User answers collected by the permission component",
                    "propertyNames": {"type": "string"},
                    "additionalProperties": {"type": "string"}
                },
                "metadata": {
                    "type": "object",
                    "description": "Optional metadata for tracking and analytics purposes. Not displayed to user.",
                    "additionalProperties": false,
                    "properties": {
                        "source": {
                            "type": "string",
                            "description": "Optional identifier for the source of this question (e.g., \"remember\" for /remember command). Used for analytics tracking."
                        }
                    }
                },
                "questions": {
                    "type": "array",
                    "description": "Questions to ask the user (1-4 questions)",
                    "minItems": 1,
                    "maxItems": 4,
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "properties": {
                            "header": {
                                "type": "string",
                                "description": "Very short label displayed as a chip/tag (max 12 chars). Examples: \"Auth method\", \"Library\", \"Approach\"."
                            },
                            "multiSelect": {
                                "type": "boolean",
                                "default": false,
                                "description": "Set to true to allow the user to select multiple options instead of just one. Use when choices are not mutually exclusive."
                            },
                            "options": {
                                "type": "array",
                                "description": "The available choices for this question. Must have 2-4 options. Each option should be a distinct, mutually exclusive choice (unless multiSelect is enabled). There should be no 'Other' option, that will be provided automatically.",
                                "minItems": 2,
                                "maxItems": 4,
                                "items": {
                                    "type": "object",
                                    "additionalProperties": false,
                                    "properties": {
                                        "description": {
                                            "type": "string",
                                            "description": "Explanation of what this option means or what will happen if chosen. Useful for providing context about trade-offs or implications."
                                        },
                                        "label": {
                                            "type": "string",
                                            "description": "The display text for this option that the user will see and select. Should be concise (1-5 words) and clearly describe the choice."
                                        },
                                        "preview": {
                                            "type": "string",
                                            "description": "Optional preview content rendered when this option is focused. Use for mockups, code snippets, or visual comparisons that help users compare options. See the tool description for the expected content format."
                                        }
                                    },
                                    "required": ["label", "description"]
                                }
                            },
                            "question": {
                                "type": "string",
                                "description": "The complete question to ask the user. Should be clear, specific, and end with a question mark. Example: \"Which library should we use for date formatting?\" If multiSelect is true, phrase it accordingly, e.g. \"Which features do you want to enable?\""
                            }
                        },
                        "required": ["question", "header", "options", "multiSelect"]
                    }
                }
            },
            "required": ["questions"]
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let questions = match parse_questions(&input) {
            Ok(questions) => questions,
            Err(message) => return Outcome::error(message),
        };
        // No interviewer means no human can be reached: the `-p`/headless path. Jack answers its
        // own call with an error result and does not invent a choice.
        let Some(asker) = ctx.interviewer() else {
            return Outcome::error(
                "AskUserQuestion needs an interactive session: this run has no one to ask \
                 (non-interactive `-p`, headless, or a child without a terminal). Decide from the \
                 information you have, or say in your reply what you need from the user.",
            );
        };
        match asker.ask(questions).await {
            // #899: the human wants to discuss. Report that instead of an answer, so the model
            // hands the conversation back rather than pressing for a choice.
            Some(answer) if answer.discuss => Outcome::ok(
                "The user wants to discuss the question rather than choose an option. Do not ask \
                 it again; reply briefly and let them steer, and pick the choice up from what they \
                 say.",
            ),
            Some(answer) => Outcome::ok(answer.to_wire_string()),
            // Esc: the human saw the question and declined. Say so rather than stalling the turn —
            // Jack reports `User declined to answer questions` and the turn moves on.
            None => Outcome::error(
                "The user declined to answer the questions. Do not ask again; continue with what \
                 you already know, or say what is blocked without an answer.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ToolContext;
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    fn ctx_with(interviewer: Option<Arc<dyn Asker>>) -> ToolContext {
        let ctx = ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "c1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        ctx.with_interviewer(interviewer)
    }

    /// Records the questions it was handed and answers them from a script.
    struct Scripted {
        labels: Vec<Vec<String>>,
        seen: Mutex<Vec<Question>>,
    }

    impl Scripted {
        fn answers(labels: &[&[&str]]) -> Arc<dyn Asker> {
            Arc::new(Self {
                labels: labels
                    .iter()
                    .map(|ls| ls.iter().map(|s| (*s).to_string()).collect())
                    .collect(),
                seen: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl Asker for Scripted {
        async fn ask(&self, questions: Vec<Question>) -> Option<Answer> {
            *self.seen.lock().unwrap() = questions.clone();
            Some(Answer {
                selections: questions
                    .iter()
                    .zip(self.labels.iter())
                    .map(|(q, labels)| (q.question.clone(), labels.clone()))
                    .collect(),
                discuss: false,
            })
        }
    }

    /// Declines every question, so the refusal path is exercised.
    struct Declining;

    #[async_trait]
    impl Asker for Declining {
        async fn ask(&self, _questions: Vec<Question>) -> Option<Answer> {
            None
        }
    }

    fn one_question() -> Value {
        json!({ "questions": [{
            "question": "Which colour should the banner be?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "A warm accent"},
                {"label": "Blue", "description": "A cool accent"},
            ],
            "multiSelect": false,
        }]})
    }

    /// The exact bytes Jack emits for a one-question single-select answer.
    const OBSERVED_ONE: &str = "User has answered your questions: \"Which colour should the banner be?\"=\"Red\". You can now continue with the user's answers in mind.";

    #[tokio::test]
    async fn a_one_question_answer_matches_the_observed_wire_string_byte_for_byte() {
        let out = AskUserQuestion::new()
            .call(
                one_question(),
                &ctx_with(Some(Scripted::answers(&[&["Red"]]))),
            )
            .await;
        let Outcome::Ok { content, .. } = out else {
            panic!("expected an answer, got {out:?}");
        };
        assert_eq!(content, OBSERVED_ONE);
    }

    /// The multi-select capture: one question, two labels, joined by `", "` inside one value.
    #[tokio::test]
    async fn a_multi_select_answer_joins_the_labels_inside_one_value() {
        let input = json!({ "questions": [{
            "question": "Which features do you want to enable?",
            "header": "Features",
            "options": [
                {"label": "Cache", "description": "Serve repeats from disk"},
                {"label": "Compress", "description": "Shrink the payload"},
                {"label": "Metrics", "description": "Emit counters"},
            ],
            "multiSelect": true,
        }]});
        let out = AskUserQuestion::new()
            .call(
                input,
                &ctx_with(Some(Scripted::answers(&[&["Cache", "Metrics"]]))),
            )
            .await;
        let Outcome::Ok { content, .. } = out else {
            panic!("expected an answer, got {out:?}");
        };
        assert_eq!(
            content,
            "User has answered your questions: \"Which features do you want to \
             enable?\"=\"Cache, Metrics\". You can now continue with the user's answers in mind."
        );
    }

    /// The observed two-question capture: one `"<q>"="<a>"` pair per question, comma separated.
    #[tokio::test]
    async fn two_questions_produce_two_ordered_pairs() {
        let input = json!({ "questions": [
            {"question": "Which database?", "header": "Database",
             "options": [{"label": "Postgres", "description": "Relational"},
                         {"label": "SQLite", "description": "Embedded"}],
             "multiSelect": false},
            {"question": "Which cache?", "header": "Cache",
             "options": [{"label": "Redis", "description": "Networked"},
                         {"label": "None", "description": "Skip it"}],
             "multiSelect": false},
        ]});
        let out = AskUserQuestion::new()
            .call(
                input,
                &ctx_with(Some(Scripted::answers(&[&["Postgres"], &["Redis"]]))),
            )
            .await;
        let Outcome::Ok { content, .. } = out else {
            panic!("expected an answer, got {out:?}");
        };
        assert_eq!(
            content,
            "User has answered your questions: \"Which database?\"=\"Postgres\", \"Which \
             cache?\"=\"Redis\". You can now continue with the user's answers in mind."
        );
    }

    /// The `-p` path: no interviewer, so the call is refused with an error result that carries no
    /// answer — `is_error: true`, no choice invented. The message must say WHY, which the bare
    /// contracted `Answer questions?` does not.
    #[tokio::test]
    async fn without_an_interviewer_the_call_is_refused_with_a_reason() {
        let out = AskUserQuestion::new()
            .call(one_question(), &ctx_with(None))
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("a `-p` run must refuse, got {out:?}");
        };
        assert!(
            message.contains("interactive session"),
            "the refusal must name the reason it cannot ask: {message}"
        );
        assert!(
            !message.contains("interactive approver"),
            "this is not a permission denial and must not borrow that wording: {message}"
        );
        assert_ne!(
            message, "Answer questions?",
            "the model needs the reason, not the pinned refusal text alone"
        );
    }

    /// Esc: the human declined. The model is told so in an error result, so the turn continues.
    #[tokio::test]
    async fn a_declined_question_is_reported_as_a_refusal() {
        let out = AskUserQuestion::new()
            .call(one_question(), &ctx_with(Some(Arc::new(Declining))))
            .await;
        let Outcome::Error { message, .. } = out else {
            panic!("a declined question must be an error result, got {out:?}");
        };
        assert!(
            message.contains("declined"),
            "the model must learn the human declined: {message}"
        );
    }

    /// The questions reach the asker parsed, in order, with every declared field intact.
    #[tokio::test]
    async fn the_asker_receives_the_parsed_questions() {
        let asker = Arc::new(Scripted {
            labels: vec![vec!["Red".to_string()]],
            seen: Mutex::new(Vec::new()),
        });
        let input = json!({ "questions": [{
            "question": "Which colour?",
            "header": "Colour",
            "options": [
                {"label": "Red", "description": "warm", "preview": "RED"},
                {"label": "Blue", "description": "cool"},
            ],
            "multiSelect": true,
        }]});
        let _ = AskUserQuestion::new()
            .call(input, &ctx_with(Some(asker.clone())))
            .await;
        let seen = asker.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].question, "Which colour?");
        assert_eq!(seen[0].header, "Colour");
        assert!(seen[0].multi_select);
        assert_eq!(seen[0].options[0].preview.as_deref(), Some("RED"));
        assert_eq!(seen[0].options[1].preview, None);
    }

    /// A malformed call is a correctable tool error, not a panic: the schema is published but the
    /// model is not trusted to honour it.
    #[tokio::test]
    async fn malformed_input_is_a_tool_error() {
        let ctx = ctx_with(Some(Scripted::answers(&[&["Red"]])));
        for (input, needle) in [
            (json!({}), "`questions` is required"),
            (json!({"questions": []}), "1 to 4"),
            (
                json!({"questions": [
                    {"question": "Q", "header": "H",
                     "options": [{"label": "A", "description": "a"}], "multiSelect": false}]}),
                "2 to 4",
            ),
            (
                json!({"questions": [
                    {"header": "H",
                     "options": [{"label": "A", "description": "a"},
                                 {"label": "B", "description": "b"}],
                     "multiSelect": false}]}),
                "questions[0].`question` is required and must be a non-empty string",
            ),
            (
                json!({"questions": [
                    {"question": "Q", "header": "H",
                     "options": [{"label": "A"}, {"label": "B", "description": "b"}],
                     "multiSelect": false}]}),
                "description is required",
            ),
        ] {
            let out = AskUserQuestion::new().call(input.clone(), &ctx).await;
            let Outcome::Error { message, .. } = out else {
                panic!("{input} must be refused, got {out:?}");
            };
            assert!(
                message.contains(needle),
                "{input}: want {needle:?} in {message:?}"
            );
        }
    }
}
