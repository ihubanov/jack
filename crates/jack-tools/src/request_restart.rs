//! The `RequestRestart` tool — an agent may *ask* for a restart, and nothing it does can
//! *cause* one (#398).
//!
//! ## The shape of the approval
//!
//! The restart is a human decision, so the tool's whole effect is to put one question in front of
//! the human at the terminal. The approval is **not** a permission-engine answer: `Decision::Ask`
//! and `Decision::Allow` only decide whether the call may run, and a settings `allow` rule, an
//! `--allowed-tools` entry, a PreToolUse hook or `bypassPermissions` can all make the call run.
//! The human's answer lives inside [`Tool::call`], behind [`ToolContext::interviewer`] — the seam
//! only a session with a live keystroke installs (the same one `AskUserQuestion` uses). So the
//! worst a bypass can do is let the prompt be shown sooner; it can never answer it.
//!
//! Without an interviewer (a `-p` session with **no viewer**, headless, a child, a test) the tool
//! refuses and says so: there is nobody to approve, and nothing was restarted. A `-p` run WITH a
//! herdr viewer does install an interviewer (`turn.rs` `.with_interviewer(inbound.hitl(...))`), so
//! the refusal is about the absence of a viewer, never about `-p` by itself.
//!
//! ## What this tool does not do
//!
//! It never re-executes the process. On approval it returns
//! `{"restartApproved": true, "reason": ...}` in the [`Outcome`] payload (see
//! [`restart_approved`]); the session's own restart path — which re-execs the installed binary
//! with `--resume` — is the only code that acts on it.
//!
//! ## Registration
//!
//! Capture-less, like `Config`/`Schedule`/`self_map`: the pinned tool capture has no
//! `RequestRestart`, so it is registered at the CLI layer rather than in
//! [`crate::default_set`] (whose names are pinned name-for-name by the description test).

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::ask_user_question::{Answer, Choice, Question};
use crate::{Outcome, Tool, ToolContext};

/// The registered name. The session's restart wiring resolves the request by this identity, and
/// `ToolRuntime` refuses a name that is not in the registry, so a model that merely writes
/// `RequestRestart` in text reaches nothing.
pub const TOOL_NAME: &str = "RequestRestart";

/// The label that means "yes, restart".
pub const RESTART_NOW: &str = "Restart now";

/// The label that means "no" — the default, and what a timeout resolves to.
pub const NOT_NOW: &str = "Not now";

/// The structured key an approved outcome carries.
const APPROVED_KEY: &str = "restartApproved";

const DESCRIPTION: &str = "Ask the human to restart Jack onto the currently installed build, \
resuming this session. This tool only ASKS: the restart happens only if a human presses the key \
that confirms it, and no hook, settings rule, pre-approval, bypass mode or model text can answer \
it. With no human at the terminal the request is refused. Use it when a change needs a restart \
to take effect, and say what you are on and what is installed.";

/// The reply when there is no interviewer: nobody can approve, so nothing happens.
const REFUSAL_NO_HUMAN: &str = "Restart requested, but nobody can approve it at this terminal: \
restarting needs a human keypress in an interactive session with a viewer, and this run has none. \
Nothing was restarted. The human can restart Jack themselves with /restart.";

/// The `RequestRestart` tool.
#[derive(Debug, Default, Clone, Copy)]
pub struct RequestRestart;

impl RequestRestart {
    /// A new `RequestRestart` tool. It holds no state.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// The reason a human gave when **approving** a restart, read straight out of an `Outcome::data`
/// payload, or `None` for any other shape (declined, Esc, refused).
///
/// The structured key is private to this module: a caller that only ever holds the JSON payload
/// (the turn observer, which is handed `data` rather than the whole [`Outcome`]) reads the answer
/// through here rather than re-spelling `"restartApproved"` and drifting from the writer.
#[must_use]
pub fn restart_approved_data(data: &Value) -> Option<&str> {
    if data.get(APPROVED_KEY).and_then(Value::as_bool) != Some(true) {
        return None;
    }
    data.get("reason").and_then(Value::as_str)
}

/// The outcome of an **approved** call carries the marker and the human's reason; the session's
/// restart path reads it from here. Any other outcome (declined, Esc, refused) yields `None`.
#[must_use]
pub fn restart_approved(outcome: &Outcome) -> Option<&str> {
    let Outcome::Ok {
        data: Some(data), ..
    } = outcome
    else {
        return None;
    };
    restart_approved_data(data)
}

/// Whether an answer chose [`RESTART_NOW`] for the single question asked.
fn answer_is_approved(answer: &Answer) -> bool {
    answer
        .selections
        .iter()
        .any(|(_, labels)| labels.iter().any(|label| label == RESTART_NOW))
}

#[async_trait]
impl Tool for RequestRestart {
    fn name(&self) -> &str {
        TOOL_NAME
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
                "reason": {
                    "type": "string",
                    "description": "Why a restart is needed, in one line — e.g. what is installed and what this process is running. Shown to the human who decides."
                }
            },
            "required": ["reason"]
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let reason = input
            .get("reason")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .unwrap_or("no reason given");
        let Some(asker) = ctx.interviewer.as_ref() else {
            return Outcome::error(REFUSAL_NO_HUMAN);
        };
        let question = Question {
            question: format!(
                "Restart Jack onto the installed build and resume this session now? \
                 Requested reason: {reason}"
            ),
            header: "Restart".to_owned(),
            options: vec![
                // #398 MEDIUM: `Not now` is FIRST, so the dialog opens with `❯ 1. Not now`
                // highlighted. The question dialog selects the highlighted row on a bare `Enter`,
                // so putting `Restart now` here would let a stray double-Enter approve a process
                // restart. Approving now REQUIRES moving the cursor to option 2 first.
                Choice {
                    label: NOT_NOW.to_owned(),
                    description: "Keep this process running.".to_owned(),
                    preview: None,
                },
                Choice {
                    label: RESTART_NOW.to_owned(),
                    description: "Re-exec the installed build with --resume.".to_owned(),
                    preview: None,
                },
            ],
            multi_select: false,
        };
        // `None` is Esc: the human saw the question and declined. Anything other than an
        // explicit `Restart now` is a No — the default answer is No, and so is a timeout.
        match asker.ask(vec![question]).await {
            Some(answer) if answer_is_approved(&answer) => Outcome::ok_with_data(
                format!(
                    "Restart approved by the human ({reason}). The restart does NOT happen yet: it \
                     runs at the END of this turn. Carry on in THIS process until you finish the \
                     turn — a change that needs the restart will still look unapplied until then, \
                     so do not re-test it in this process and do not call RequestRestart again. \
                     End the turn now."
                ),
                json!({ "restartApproved": true, "reason": reason }),
            ),
            Some(_) => Outcome::ok_with_data(
                "The human chose not to restart. Nothing was restarted; do not ask again unless \
                 something changes.",
                json!({ "restartApproved": false, "reason": reason }),
            ),
            None => Outcome::ok_with_data(
                "The human did not approve a restart. Nothing was restarted; do not ask again \
                 unless something changes.",
                json!({ "restartApproved": false, "reason": reason }),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ask_user_question::{Asker, Interviewer};
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};

    /// Records the questions it was given and returns a fixed answer.
    struct Fixed {
        answer: Option<Answer>,
        seen: Arc<Mutex<Vec<Question>>>,
    }

    #[async_trait]
    impl Asker for Fixed {
        async fn ask(&self, questions: Vec<Question>) -> Option<Answer> {
            *self.seen.lock().unwrap() = questions;
            self.answer.clone()
        }
    }

    fn answer_with(label: &str) -> Answer {
        Answer {
            selections: vec![("q".to_owned(), vec![label.to_owned()])],
            discuss: false,
        }
    }

    fn interviewer(answer: Option<Answer>) -> (Interviewer, Arc<Mutex<Vec<Question>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let asker = Arc::new(Fixed {
            answer,
            seen: Arc::clone(&seen),
        });
        (asker, seen)
    }

    fn ctx(interviewer: Option<Interviewer>) -> ToolContext {
        ToolContext {
            workspace_root: PathBuf::from("/w"),
            cwd: PathBuf::from("/w"),
            call_id: "t1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    #[test]
    fn name_is_the_registered_identity() {
        assert_eq!(RequestRestart::new().name(), "RequestRestart");
    }

    #[test]
    fn schema_requires_a_reason_and_accepts_nothing_else() {
        let schema = RequestRestart::new().schema();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["additionalProperties"], json!(false));
        assert_eq!(schema["required"], json!(["reason"]));
        assert!(schema["properties"]["reason"].is_object());
    }

    #[tokio::test]
    async fn with_no_human_the_request_is_refused_and_says_nothing_restarted() {
        // `-p`, headless, a child, a test: no interviewer, so nobody can approve.
        let out = RequestRestart::new()
            .call(json!({ "reason": "0.2.3928 installed" }), &ctx(None))
            .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("keypress"));
                assert!(message.contains("Nothing was restarted"));
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_yes_approves_and_carries_the_reason() {
        let (asker, seen) = interviewer(Some(answer_with(RESTART_NOW)));
        let out = RequestRestart::new()
            .call(json!({ "reason": "0.2.3928 installed" }), &ctx(Some(asker)))
            .await;
        assert_eq!(restart_approved(&out), Some("0.2.3928 installed"));
        // The prompt offered exactly the two answers, single-select, and named the reason.
        let asked = seen.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert!(!asked[0].multi_select);
        let labels: Vec<&str> = asked[0].options.iter().map(|o| o.label.as_str()).collect();
        // `Not now` is offered FIRST so the dialog opens on the decline: a bare Enter can never
        // approve a restart without the human moving the cursor to `Restart now`.
        assert_eq!(labels, vec![NOT_NOW, RESTART_NOW]);
        assert!(asked[0].question.contains("0.2.3928 installed"));
    }

    #[tokio::test]
    async fn a_no_declines_without_approving() {
        let (asker, _) = interviewer(Some(answer_with(NOT_NOW)));
        let out = RequestRestart::new()
            .call(json!({ "reason": "x" }), &ctx(Some(asker)))
            .await;
        assert_eq!(restart_approved(&out), None);
        match out {
            Outcome::Ok { content, data } => {
                assert!(content.contains("not to restart"), "{content}");
                assert_eq!(data.unwrap()[APPROVED_KEY], json!(false));
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn esc_is_a_no_by_default() {
        // `None` is the human declining (Esc) — and the default and timeout answer, which is No.
        let (asker, _) = interviewer(None);
        let out = RequestRestart::new()
            .call(json!({ "reason": "x" }), &ctx(Some(asker)))
            .await;
        assert_eq!(restart_approved(&out), None);
    }

    #[tokio::test]
    async fn a_missing_reason_still_asks_and_says_so() {
        let (asker, seen) = interviewer(Some(answer_with(NOT_NOW)));
        let _ = RequestRestart::new()
            .call(json!({}), &ctx(Some(asker)))
            .await;
        assert!(seen.lock().unwrap()[0].question.contains("no reason given"));
    }

    /// #782 part 3: `approved` must say the restart happens at the END of THIS turn. The model
    /// read "approved", carried on in the same process, hit the same refusal, and was then told
    /// by the repeat-call guard that "nothing changed" — so the text has to say plainly that the
    /// restart is deferred to the turn end and the model should end the turn now.
    #[tokio::test]
    async fn an_approval_says_the_restart_runs_at_the_end_of_this_turn() {
        let (asker, _) = interviewer(Some(answer_with(RESTART_NOW)));
        let out = RequestRestart::new()
            .call(json!({ "reason": "0.2.3928 installed" }), &ctx(Some(asker)))
            .await;
        let Outcome::Ok { content, data } = out else {
            panic!("expected the approval Ok");
        };
        assert_eq!(
            restart_approved_data(&data.unwrap()),
            Some("0.2.3928 installed")
        );
        let lower = content.to_lowercase();
        assert!(
            lower.contains("end of this turn"),
            "the result must say WHEN the restart happens: {content}"
        );
        assert!(
            lower.contains("end the turn now"),
            "the result must tell the model to end the turn: {content}"
        );
        assert!(
            lower.contains("does not happen yet"),
            "the result must say it is not immediate: {content}"
        );
    }
}
