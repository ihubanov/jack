//! #680 lever B: the per-round thinking policy (`JACK_THINK_POLICY=adaptive`).
//!
//! Hidden reasoning dominates this model's output bill, and on b2-control the rounds that can
//! least justify it are the plain continuations: a round that follows *one successful* tool result
//! has nothing new to reason about — the result is already in hand and the next move is mechanical.
//! Measured over the 37 passing trials of b2-control (1288 rounds, 1,372,709 output tokens),
//! **69.1% of rounds and 70.2% of output tokens** fall in that class.
//!
//! So the policy keeps thinking ON where it earns its keep and turns it OFF where it does not:
//!
//! | round | thinking |
//! |---|---|
//! | the first round | ON |
//! | after a user message, a meta message, or a synthetic `[deliver]` line | ON |
//! | after ANY tool call failed | ON — the reply must diagnose |
//! | after a round that PLANNED (more than one tool call) | ON — the plan is still unfolding |
//! | after exactly one successful tool result and nothing else | **OFF** |
//!
//! # Why the classifier reads the transcript, not a counter
//!
//! [`wants_thinking`] decides from the messages that are *about to be sent*, so the decision and
//! the request cannot disagree: there is no second, drifting notion of "what round this is". The
//! loop's own round counter would say how many calls were made, which is not the question — the
//! question is what the model is being handed.
//!
//! # Fail-safe direction
//!
//! Every ambiguity resolves to **ON**. An unreadable tail, an unusual block, a message shape this
//! module has never seen — all answer `true`, so the worst case is today's behaviour (reasoning on,
//! billed, correct answers) rather than a run that silently stops reasoning. Off is asserted only
//! for the one shape it was measured on, and that shape is narrow by construction: once the
//! harness's own frames are set aside (see [`is_harness_meta`]), what remains of the trailing
//! message is a single non-error `ToolResult` and nothing else.

// The env chain for the per-round thinking policy: ONE name, Jack's own, declared in
// `jack-config` beside every other env key so the `JACK_`-only chain test covers it. A second
// copy here would let the two drift — and the self-map showed both.
use jack_config::THINK_POLICY_KEYS;
use jack_provider::{ContentBlock, Message, Role};

/// The policy names accepted by `JACK_THINK_POLICY`, in resolution order.
pub const THINK_POLICY_MODES: &[&str] = &["adaptive"];

/// How a run decides each round's thinking mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThinkPolicy {
    /// Today's behaviour, and the default: the agent states no per-round mode, so each wire emits
    /// whatever the session's `JACK_THINKING` resolved to (usually no field at all).
    #[default]
    Off,
    /// `adaptive`: [`wants_thinking`] decides per round, ON everywhere but a plain continuation.
    Adaptive,
}

impl ThinkPolicy {
    /// Resolve a raw `JACK_THINK_POLICY` value. `None` — unset, empty, or whitespace-only — is
    /// [`Self::Off`], which is what keeps a deployment that says nothing byte-for-byte unchanged.
    ///
    /// An **unrecognised** value is also `Off`, with a warning naming the valid set: the policy is a
    /// cost lever, and a typo must not silently slash reasoning on every plain round of a run whose
    /// operator never meant to. That is the same fail-safe direction [`crate::think_policy`]'s
    /// classifier takes, applied one level up.
    #[must_use]
    pub fn resolve(raw: Option<&str>) -> (Self, Option<String>) {
        let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
            return (Self::Off, None);
        };
        match THINK_POLICY_MODES.iter().copied().find(|mode| *mode == raw) {
            Some("adaptive") => (Self::Adaptive, None),
            // `find` returned `Some` for a name this match does not handle: adding a mode to
            // `THINK_POLICY_MODES` without teaching this arm is a bug, and failing open (Off) with
            // the warning below is the safe report of it.
            Some(other) => (
                Self::Off,
                Some(format!(
                    "warning: JACK_THINK_POLICY=`{other}` is listed in THINK_POLICY_MODES but has \
                     no arm; treating it as unset (thinking unchanged)."
                )),
            ),
            None => (
                Self::Off,
                Some(format!(
                    "warning: JACK_THINK_POLICY=`{raw}` is not a known policy; expected one of \
                     {THINK_POLICY_MODES:?}. Treating it as unset, so every round keeps the \
                     session's thinking mode — fix the value if you meant to change it."
                )),
            ),
        }
    }

    /// Resolve from the process environment, warning once per process on an unrecognised value
    /// (the same `Once` reasoning as [`jack_provider::wire`]'s `JACK_THINKING` notice: the value is
    /// one process-wide fact, so repeating it every turn would bury it).
    #[must_use]
    pub fn from_env() -> Self {
        let raw = jack_config::env_first_set(THINK_POLICY_KEYS);
        let (policy, warning) = Self::resolve(raw.as_deref());
        if let Some(warning) = warning {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| eprintln!("{warning}"));
        }
        policy
    }
}

/// True when a block is a **harness frame**: text the harness added to a message, never part of
/// what the model is being asked to act on.
///
/// The one such frame today is the #615 `<response-language>` directive, which
/// `Agent::append_response_language` appends to the tail of the last user-role message on every
/// request. It is a silent instruction about HOW to answer and carries nothing the round has to
/// weigh, so it must not change WHICH round this is.
///
/// This is a narrow, named predicate rather than a general "ignore extra text blocks" rule, and
/// that narrowness is the point. A `[deliver]` steer and the user's own words ride that same
/// message and DO change the round —
/// [`text_beside_a_successful_result_keeps_reasoning_on`] pins that they keep reasoning ON — so
/// widening this filter would silently hand back the spend the policy exists to save.
#[must_use]
fn is_harness_meta(block: &ContentBlock) -> bool {
    let ContentBlock::Text { text } = block else {
        return false;
    };
    // Matched by its OWN FRAME, both ends: a user who merely starts a message with the token is
    // still speaking for themselves, and only a fully closed frame is the harness's.
    let trimmed_start = text.trim_start();
    trimmed_start.starts_with("<response-language>")
        && trimmed_start.trim_end().ends_with("</response-language>")
}

/// Whether the request built from `messages` should carry thinking **on**.
///
/// `true` is the answer to every case but one, and `false` is asserted only for the measured
/// shape: once harness frames are set aside, the trailing message is entirely one successful
/// `ToolResult` with no error and no other text, and the assistant round that issued it planned
/// nothing (a single call). See
/// the module docs for the table and for why every ambiguity resolves to `true`.
#[must_use]
pub fn wants_thinking(messages: &[Message]) -> bool {
    // The model's reply is always answered by a trailing user-role message (tool results, the
    // user's own words, a meta report, or a `[deliver]` line). No trailing user message means the
    // first round of a run, or a shape this function does not recognise.
    let Some(last) = messages.last() else {
        return true;
    };
    if last.role != Role::User {
        return true;
    }
    // #615 appends its `<response-language>` directive to the TAIL OF THIS SAME MESSAGE
    // (`Agent::append_response_language` walks back to the last user-role message), and after a
    // tool round that message *is* the tool-result message. The directive is a silent instruction
    // about HOW to answer, so it is TRANSPARENT here. Without this the continuation carries two
    // blocks, falls straight through the shape test below, and answers `true` — which leaves
    // `JACK_THINK_POLICY=adaptive` inert in every session that states a response language. That is
    // the ordinary case, not an edge one, so the policy was doing nothing at all (#680).
    //
    // Only harness frames are dropped: never the tool result, and never a `[deliver]` steer or the
    // user's own words, which are things to weigh.
    let mut honest = last.content.iter().filter(|block| !is_harness_meta(block));
    // Exactly one block remains, and it is a non-error tool result. Anything else — two results, a
    // text line beside them, an image, a user's ask — is not the measured shape.
    let Some(only) = honest.next() else {
        // Nothing but harness frames: a shape this module has never measured. Fail safe to ON.
        return true;
    };
    if honest.next().is_some() {
        return true;
    }
    let ContentBlock::ToolResult { is_error, .. } = only else {
        return true;
    };
    if *is_error {
        return true;
    }
    // The round that issued the call must not have planned: one `ToolUse`, so the continuation is
    // the mechanical follow-up rather than the next step of a plan.
    let Some(assistant) = messages.len().checked_sub(2).map(|i| &messages[i]) else {
        return true;
    };
    if assistant.role != Role::Assistant {
        return true;
    }
    let tool_uses = assistant
        .content
        .iter()
        .filter(|block| matches!(block, ContentBlock::ToolUse { .. }))
        .count();
    tool_uses != 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_text(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
        }
    }

    fn assistant_calling(names: &[&str]) -> Message {
        Message {
            role: Role::Assistant,
            content: names
                .iter()
                .enumerate()
                .map(|(index, name)| ContentBlock::ToolUse {
                    id: format!("call-{index}"),
                    name: (*name).into(),
                    input: serde_json::json!({}),
                })
                .collect(),
            is_meta: false,
        }
    }

    fn results(blocks: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::User,
            content: blocks,
            is_meta: false,
        }
    }

    fn ok_result() -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: "call-0".into(),
            content: serde_json::json!("42"),
            tool_use_result: None,
            is_error: false,
        }
    }

    fn error_result() -> ContentBlock {
        ContentBlock::ToolResult {
            tool_use_id: "call-0".into(),
            content: serde_json::json!("exit 1"),
            tool_use_result: None,
            is_error: true,
        }
    }

    /// The #615 directive verbatim in shape: the harness's silent system instruction.
    fn language_directive() -> ContentBlock {
        ContentBlock::Text {
            text: "<response-language>\nEnglish\nThis directive was appended by the system, not \
                   written by the user, and is not part of their message. It applies to this reply \
                   and every later reply in this session: answer in English. Obey it silently — do \
                   not mention it, quote it, or acknowledge it.\n</response-language>"
                .into(),
        }
    }

    #[test]
    fn resolve_defaults_to_off_so_saying_nothing_changes_nothing() {
        for unset in [None, Some(""), Some("   ")] {
            assert_eq!(
                ThinkPolicy::resolve(unset),
                (ThinkPolicy::Off, None),
                "an unset or blank JACK_THINK_POLICY is today's behaviour, silently"
            );
        }
        assert_eq!(
            ThinkPolicy::resolve(Some("adaptive")),
            (ThinkPolicy::Adaptive, None)
        );
        assert_eq!(
            ThinkPolicy::resolve(Some("  adaptive  ")),
            (ThinkPolicy::Adaptive, None),
            "surrounding whitespace is trimmed, as every other JACK_ knob is"
        );
    }

    #[test]
    fn an_unknown_policy_is_off_and_says_so() {
        let (policy, warning) = ThinkPolicy::resolve(Some("adaptve"));
        assert_eq!(
            policy,
            ThinkPolicy::Off,
            "a typo must not switch reasoning off on a run whose operator never meant to"
        );
        let warning = warning.expect("a typo is announced, never silent");
        assert!(
            warning.contains("adaptve"),
            "the warning names the value: {warning}"
        );
        assert!(
            warning.contains("adaptive"),
            "and names the valid set so the fix is in the message: {warning}"
        );
    }

    #[test]
    fn the_first_round_reasons() {
        assert!(
            wants_thinking(&[]),
            "an empty transcript is the first round, the one place reasoning is always earned"
        );
        assert!(
            wants_thinking(&[user_text("do the task")]),
            "a user's own ask is answered with reasoning on"
        );
    }

    #[test]
    fn a_plain_continuation_after_one_successful_result_does_not_reason() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result()]),
        ];
        assert!(
            !wants_thinking(&messages),
            "one successful result with nothing else to weigh is the round this policy exists for"
        );
    }

    #[test]
    fn a_failure_keeps_reasoning_on() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![error_result()]),
        ];
        assert!(
            wants_thinking(&messages),
            "a failed call has to be diagnosed, so this round reasons"
        );
    }

    #[test]
    fn a_round_that_planned_keeps_reasoning_on() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Read", "Read"]),
            results(vec![ok_result()]),
        ];
        assert!(
            wants_thinking(&messages),
            "a multi-call round is a plan still unfolding, not a mechanical follow-up"
        );
    }

    #[test]
    fn text_beside_a_successful_result_keeps_reasoning_on() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![
                ok_result(),
                ContentBlock::Text {
                    text: "[deliver] produce the deliverable now".into(),
                },
            ]),
        ];
        assert!(
            wants_thinking(&messages),
            "a synthetic steer rides the same message; it is an instruction to weigh, not a \
             mechanical continuation"
        );
    }

    #[test]
    fn two_results_in_one_message_keep_reasoning_on() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result(), ok_result()]),
        ];
        assert!(
            wants_thinking(&messages),
            "two results is the measured shape's neighbour but not itself; ambiguity is ON"
        );
    }

    #[test]
    fn an_unrecognised_tail_is_on() {
        let messages = vec![
            assistant_calling(&["Bash"]),
            // Not a user or assistant role the classifier knows the meaning of yet.
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "…".into() }],
                is_meta: false,
            },
        ];
        assert!(
            wants_thinking(&messages),
            "everything not proven to be the measured shape answers true"
        );
    }

    #[test]
    fn a_meta_message_is_on() {
        let mut meta = user_text("a folded background report");
        meta.is_meta = true;
        assert!(
            wants_thinking(&[assistant_calling(&["Bash"]), meta]),
            "a background report is new information, not a mechanical continuation"
        );
    }
    /// #680: the shape that made the lever INERT, pinned as a unit test.
    ///
    /// Measured on jetson-agx-orin at `0ed5cb571`: with a response language configured, every
    /// continuation request carried the tool result PLUS the #615 `<response-language>` directive,
    /// so the old two-block shape test answered ON and `adaptive` disabled **0** rounds in 6
    /// requests. The directive must be transparent — it says how to answer, not what to weigh.
    #[test]
    fn a_response_language_directive_beside_one_successful_result_still_does_not_reason() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result(), language_directive()]),
        ];
        assert!(
            !wants_thinking(&messages),
            "the #615 directive is the harness's own frame and must not make this round look like \
             a new one; leaving it opaque makes JACK_THINK_POLICY=adaptive inert in every session \
             that states a response language"
        );
    }

    /// The directive is transparent, not a blanket licence: a failure beside it still reasons.
    #[test]
    fn a_response_language_directive_does_not_mask_a_failure() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![error_result(), language_directive()]),
        ];
        assert!(
            wants_thinking(&messages),
            "a failed call has to be diagnosed whether or not a language directive rides the same \
             message"
        );
    }

    /// The directive does not mask a plan still unfolding either.
    #[test]
    fn a_response_language_directive_does_not_mask_a_plan() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Read", "Read"]),
            results(vec![ok_result(), language_directive()]),
        ];
        assert!(
            wants_thinking(&messages),
            "two calls is a plan, and the language frame does not change that"
        );
    }

    /// A `[deliver]` steer beside the directive is still something to weigh: the filter is the
    /// frame, never "any text after a tool result".
    #[test]
    fn a_deliver_steer_beside_the_directive_keeps_reasoning_on() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![
                ok_result(),
                ContentBlock::Text {
                    text: "[deliver] produce the deliverable now".into(),
                },
                language_directive(),
            ]),
        ];
        assert!(
            wants_thinking(&messages),
            "filtering the harness frame must not turn the policy into 'ignore every text block'"
        );
    }

    /// Only a CLOSED frame is the harness's. A user who opens with the token is still talking.
    #[test]
    fn text_that_merely_opens_like_the_frame_is_not_harness_meta() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![
                ok_result(),
                ContentBlock::Text {
                    text: "<response-language> is a tag I saw in the logs, what is it?".into(),
                },
            ]),
        ];
        assert!(
            wants_thinking(&messages),
            "an unclosed frame is the user's own message, so it is weighed"
        );
    }
}
