//! The per-round thinking policy (`JACK_THINK_POLICY`), in two modes: `adaptive` (#680 lever B)
//! and `budget` (#661).
//!
//! Hidden reasoning dominates this model's output bill, and on b2-control the rounds that can
//! least justify it are the plain continuations: a round that follows *one successful* tool result
//! has nothing new to reason about — the result is already in hand and the next move is mechanical.
//! Measured over the 37 passing trials of b2-control (1288 rounds, 1,372,709 output tokens),
//! **69.1% of rounds and 70.2% of output tokens** fall in that class.
//!
//! Both modes classify the round with the SAME predicate ([`wants_thinking`]); they differ only in
//! what they do with the answer.
//!
//! ## `adaptive` — thinking OFF on the mechanical rounds
//!
//! | round | thinking |
//! |---|---|
//! | the first round | ON |
//! | after a user message, a meta message, or a synthetic `[deliver]` line | ON |
//! | after ANY tool call failed | ON — the reply must diagnose |
//! | after a round that PLANNED (more than one tool call) | ON — the plan is still unfolding |
//! | after exactly one successful tool result and nothing else | **OFF** |
//!
//! ## `budget` — FULL reasoning on the rounds that need it, a CAPPED budget on the rest
//!
//! `budget` never states a thinking mode at all (so the session's `JACK_THINKING` stands, exactly
//! as under [`ThinkPolicy::Off`]). What it changes is the **per-call effort hint**, the measured
//! lever: on a plain continuation it sends `effort = "low"`, which the Messages wire carries as
//! `output_config.effort` and the OpenAI-compatible wire as the numeric
//! `chat_template_kwargs.reasoning_effort`. Measured, `low` (=25 on that wire) cut completion
//! tokens 496 → 355.
//!
//! | round | effort stated | why |
//! |---|---|---|
//! | the first round | none — the session's own effort stands | the task is being read for the first time |
//! | after a user/meta message or a `[deliver]` steer | none | something new to weigh |
//! | after ANY tool call failed | none | the reply must be free to diagnose |
//! | after a round that PLANNED | none | the plan is still unfolding |
//! | after exactly one successful tool result | **the cap** (`"low"` by default) | mechanical follow-up; the measured lever |
//!
//! The cap is `low` by default — the one rung the measurement covers — and a deployment that wants
//! a different one declares `JACK_THINK_BUDGET_EFFORT` (see [`resolve_budget_effort`]). The
//! DEFAULT is deliberately the measured rung rather than a fresh numeric knob, so an undeclared
//! deployment sends exactly the request the measurement describes. On a wire that cannot honour a
//! per-call effort (see [`jack_provider::Provider::accepts_effort`]) `budget` states nothing — it
//! falls back to the shipped path rather than inventing a field.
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
use jack_config::{THINK_BUDGET_EFFORT_KEYS, THINK_POLICY_KEYS};
use jack_provider::{ContentBlock, Message, Role};

/// The policy names accepted by `JACK_THINK_POLICY`, in resolution order.
pub const THINK_POLICY_MODES: &[&str] = &["adaptive", "budget"];

/// The effort levels `JACK_THINK_BUDGET_EFFORT` accepts — the same four `--effort` accepts
/// (`low`, `medium`, `high`, `max`) — stated here as `&'static str` because the cap travels to the
/// wire as [`jack_provider::CallOptions::effort`], whose field is `Option<&'static str>`.
///
/// A named table rather than a parse: the resolved value must be one of these literals, so an
/// arbitrary `String` from the environment can never reach the wire. `xhigh` — the spelling a
/// provider states on the wire — is accepted as an alias of `max` for the same reason
/// [`crate::effort`] orders them as one rung.
pub const BUDGET_EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "max"];

/// The DEFAULT per-call effort hint `budget` states on a routine follow-up (#661).
///
/// `low` is the rung the measurement covers (496 → 355 completion tokens), so it is what a
/// deployment that says nothing sends — the request the measurement describes, not a guess. It is
/// the same vocabulary [`jack_provider::CallOptions::effort`] and `--effort` already use.
///
/// It is a **default**, not a fixed cap: `JACK_THINK_BUDGET_EFFORT` overrides it (see
/// [`resolve_budget_effort`]), because how much a routine round should be allowed to spend is a
/// deployment's decision. `low` stays the default so the shipped behaviour remains the measured one.
pub const BUDGET_EFFORT: &str = "low";

/// Resolve a raw `JACK_THINK_BUDGET_EFFORT` value to the level the cap states, plus a warning when
/// one is owed.
///
/// `None` — unset, empty, or whitespace-only — is [`BUDGET_EFFORT`] with no warning: saying nothing
/// keeps the measured rung, so an undeclared deployment is byte-for-byte unchanged.
///
/// An **unrecognised** value also answers [`BUDGET_EFFORT`], with a warning naming the valid set.
/// That is the same fail-safe direction [`ThinkPolicy::resolve`] takes: the cap is a cost lever, and
/// a typo must not silently send a level nobody measured on exactly the rounds the lever exists
/// for. Answering the default keeps the run on the request the measurement covers.
///
/// The answer is `&'static str` because it travels as [`jack_provider::CallOptions::effort`]: only a
/// literal drawn from [`BUDGET_EFFORT_LEVELS`] can ever be returned, never a slice of what the
/// operator typed — an arbitrary `String` from the environment must not reach the wire.
#[must_use]
pub fn resolve_budget_effort(raw: Option<&str>) -> (&'static str, Option<String>) {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return (BUDGET_EFFORT, None);
    };
    // `max` and `xhigh` are one rung (`crate::effort` orders them so), and the wire's own spelling
    // is accepted rather than warned about — an operator copying it from a provider's message has
    // asked for the top rung, not for a typo.
    let wanted = if raw.eq_ignore_ascii_case("xhigh") {
        "max"
    } else {
        raw
    };
    match BUDGET_EFFORT_LEVELS
        .iter()
        .copied()
        .find(|level| level.eq_ignore_ascii_case(wanted))
    {
        Some(level) => (level, None),
        None => (
            BUDGET_EFFORT,
            Some(format!(
                "warning: JACK_THINK_BUDGET_EFFORT=`{raw}` is not a known effort level; expected one \
                 of {BUDGET_EFFORT_LEVELS:?}. Keeping `{BUDGET_EFFORT}` — fix the value if you \
                 meant to change the cap."
            )),
        ),
    }
}

/// Resolve [`THINK_BUDGET_EFFORT_KEYS`] from the process environment, warning once per process on
/// an unrecognised value (the same `Once` reasoning as [`ThinkPolicy::from_env`]: the value is one
/// process-wide fact, so repeating it every round would bury it).
#[must_use]
pub fn budget_effort_from_env() -> &'static str {
    let raw = jack_config::env_first_set(THINK_BUDGET_EFFORT_KEYS);
    let (level, warning) = resolve_budget_effort(raw.as_deref());
    if let Some(warning) = warning {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| crate::diag::emit(&warning));
    }
    level
}

/// How a run decides each round's thinking mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ThinkPolicy {
    /// Today's behaviour, and the default: the agent states no per-round mode, so each wire emits
    /// whatever the session's `JACK_THINKING` resolved to (usually no field at all).
    #[default]
    Off,
    /// `adaptive`: [`wants_thinking`] decides per round, ON everywhere but a plain continuation,
    /// and the OFF rounds state `thinking: disabled`.
    Adaptive,
    /// `budget` (#661): [`wants_thinking`] decides per round, but the plain continuations are
    /// **capped** rather than silenced — they state `effort` at the carried level and no thinking
    /// mode at all, so the session's own mode stands and the round simply reasons less. Every other
    /// round states nothing, i.e. the full session budget.
    ///
    /// The level travels INSIDE the variant rather than beside it: the cap and the policy that
    /// applies it are one decision, so there is no state where one is set and the other is stale,
    /// and every match on `Budget` must say which level it is acting on. It is always a level from
    /// [`BUDGET_EFFORT_LEVELS`] — [`ThinkPolicy::resolve`] states the default,
    /// [`ThinkPolicy::from_env`] the resolved one — which is what lets it stay `&'static str` and
    /// reach [`jack_provider::CallOptions::effort`] without an allocation or a guess.
    Budget(&'static str),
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
            // #661: `budget` carries its cap. The DEFAULT here is the measured rung, so a caller
            // that resolves the policy alone still gets the request the measurement describes; the
            // environment path below states the deployment's own level instead.
            Some("budget") => (Self::Budget(BUDGET_EFFORT), None),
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
    ///
    /// `budget` also picks up its **cap** here, from `JACK_THINK_BUDGET_EFFORT` ([`BUDGET_EFFORT`]
    /// when that is unset): the policy and the level it applies are one decision, so they resolve
    /// together and a run cannot hold a `Budget` whose cap nobody chose. The other modes read no
    /// second key — their compat answer must not depend on an environment variable they never use.
    #[must_use]
    pub fn from_env() -> Self {
        let raw = jack_config::env_first_set(THINK_POLICY_KEYS);
        let (policy, warning) = Self::resolve(raw.as_deref());
        if let Some(warning) = warning {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| crate::diag::emit(&warning));
        }
        // The cap is a deployment's choice, read once per run beside the policy: a cap that changed
        // halfway through a run would make the policy's own account of the spend a lie.
        if matches!(policy, Self::Budget(_)) {
            return Self::Budget(budget_effort_from_env());
        }
        policy
    }
}

/// The per-call effort hint `budget` states on a routine follow-up (#661), or `None` for the full
/// session budget.
///
/// Both halves are required, and the second is not a formality — the same rule
/// [`crate::reasoning::effort_ladder_applies`] applies to the rewrite ladder. A wire that cannot
/// honour a per-call effort must not be asked differently for nothing, so on such a wire `budget`
/// sends exactly today's request. The trait default is `false`, so a provider that has not measured
/// its wire states the cap nowhere rather than inventing a field.
///
/// `routine` is [`wants_thinking`]'s answer, inverted: `true` means the round is a plain
/// continuation after one successful tool result — the only class this cap applies to.
///
/// `cap` is the level the deployment declared through `JACK_THINK_BUDGET_EFFORT` (see
/// [`budget_effort_from_env`]), defaulting to [`BUDGET_EFFORT`]. It is a parameter rather than a
/// constant read here so the predicate stays pure and this module stays free of a second
/// environment read: the level is resolved ONCE per run, beside the policy, and handed down. Every
/// value passed must come from [`BUDGET_EFFORT_LEVELS`] — the resolver guarantees it, and that
/// guarantee is what lets the field stay `Option<&'static str>`.
#[must_use]
pub fn capped_effort(
    routine: bool,
    provider_accepts_effort: bool,
    cap: &'static str,
) -> Option<&'static str> {
    (routine && provider_accepts_effort).then_some(cap)
}

/// True when a block is a **harness frame**: text the harness added to a message, never part of
/// what the model is being asked to act on.
///
/// The one such frame today is the #615 `<response-language>` directive, which
/// `Agent::append_response_language` pushes as its own trailing message on every request (#431 —
/// it used to be spliced onto the last user-role message, which rewrote a message an earlier
/// request had already sent). It is a silent instruction about HOW to answer and carries nothing
/// the round has to weigh, so it must not change WHICH round this is. Both seats are handled: a
/// standalone trailing frame message, and a frame riding beside a tool result.
///
/// This is a narrow, named predicate rather than a general "ignore extra text blocks" rule, and
/// that narrowness is the point. A `[deliver]` steer and the user's own words ride that same
/// message and DO change the round —
/// [`text_beside_a_successful_result_keeps_reasoning_on`] pins that they keep reasoning ON — so
/// widening this filter would silently hand back the spend the policy exists to save.
/// The sentence the harness writes inside its own `<response-language>` frame (#615).
///
/// Shared with [`crate::agent`]'s `response_language_directive` so the frame's wording and the
/// predicate that recognises it cannot drift: if the directive changes, this follows.
pub(crate) const RESPONSE_LANGUAGE_FRAME_MARKER: &str =
    "This directive was appended by the system, not written by the user, and is not part of their \
     message.";

/// True when a **message** is a harness frame: the harness marked it `is_meta` AND every block in
/// it is the `<response-language>` directive the harness itself writes.
///
/// #525: shape alone is not proof of origin. An operator's own message and a hook's
/// `additionalContext` are both able to carry a closed `<response-language>` pair, and the hook's
/// context is `is_meta` as well — so the message must be the harness's AND the text must be the
/// directive's.
#[must_use]
pub(crate) fn is_harness_frame_message(message: &Message) -> bool {
    message.role == Role::User
        && message.is_meta
        && !message.content.is_empty()
        && message.content.iter().all(is_harness_meta)
}

/// True when a **message** is nothing but per-call preamble frames (#810) — the deferred-tools
/// stubs, the teammate roster — so the assistant round behind it can be reached.
#[must_use]
fn is_preamble_only(message: &Message) -> bool {
    message.is_meta && !message.content.is_empty() && message.content.iter().all(is_harness_meta)
}

/// True when a block is a **volatile preamble** the harness itself wrote on this call: the
/// deferred-tools stub block (`<available-deferred-tools>`) or the live-teammate roster
/// (`<teammates>`).
///
/// #810: since #431 part 2 both ride the per-call tail, so both sit in the message list beside the
/// tool result — and, when a trailing ask is present, BETWEEN the assistant round and that result.
/// They are catalogue and status, never something to weigh, and a round's thinking must not turn on
/// because a sitting opened a server-side cache break. Matched by the harness's OWN closed tag pair;
/// neither tag is something a model writes into a request, and the `is_meta` gate on the message
/// covers an operator who types one.
#[must_use]
pub(crate) fn is_volatile_preamble(text: &str) -> bool {
    let trimmed = text.trim();
    (trimmed.starts_with("<available-deferred-tools>")
        && trimmed.ends_with("</available-deferred-tools>"))
        || (trimmed.starts_with("<teammates>") && trimmed.ends_with("</teammates>"))
}

/// The harness's **re-seat frame** opening (#810) — `RESEAT_ALREADY_DELIVERED_FRAME` in `agent.rs`,
/// written above the verbatim standing ask whenever the fold re-seats it.
///
/// Matched on the whole opening clause, not the bare `[harness]` tag: an operator's own turn can
/// spell `[harness]` on a line, and only the re-seat frame carries this wording.
const RESEAT_FRAME_PREFIX: &str =
    "[harness] The message directly below is this turn's standing instruction";

/// True when a message is the harness **re-seating the standing ask** (#810): the frame above a
/// repeated ask.
///
/// The row is deliberately not `is_meta` (dynmem must not mistake the repeated ask for a new one),
/// so [`is_harness_frame_message`] does not see it — yet it is the harness's own row all the same.
/// The ask it repeats was already delivered, and re-shown is not re-asked, so a continuation behind
/// it is still the mechanical follow-up. Measured on the #680 witness: the tail was
/// `tool result → re-seat frame+ask → <response-language>`, the peel stopped on the re-seat, and the
/// shape test called an ordinary continuation unrecognised and answered ON.
#[must_use]
fn is_reseat_frame_message(message: &Message) -> bool {
    let Some(ContentBlock::Text { text }) = message.content.first() else {
        return false;
    };
    text.trim_start().starts_with(RESEAT_FRAME_PREFIX) && message.content.len() > 1
}

/// True when a block is a **harness frame**: text the harness added to a message, never part of
/// what the model is being asked to act on.
#[must_use]
pub(crate) fn is_harness_meta(block: &ContentBlock) -> bool {
    let ContentBlock::Text { text } = block else {
        return false;
    };
    // #810: a per-call preamble frame is harness text by the same argument as the directive below —
    // the harness wrote it, and nothing in it is the model's to weigh.
    if is_volatile_preamble(text) {
        return true;
    }
    // Matched by its OWN FRAME, both ends: a user who merely starts a message with the token is
    // still speaking for themselves, and only a fully closed frame is the harness's.
    let trimmed_start = text.trim_start();
    // #525: a closed tag pair is not proof of origin — the block must also carry the directive text
    // the harness writes. A hook's `additionalContext` or an operator's own closed frame is text to
    // weigh, even when it is shaped like the directive.
    trimmed_start.starts_with("<response-language>")
        && trimmed_start.trim_end().ends_with("</response-language>")
        && text.contains(RESPONSE_LANGUAGE_FRAME_MARKER)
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
    // #431: the #615 directive is pushed as its OWN trailing message, so the message this
    // classifier looks at is the harness frame alone and the round it describes is one message
    // further back. A trailing message that carries nothing but harness frames is therefore
    // TRANSPARENT — peeled off here, the same round the spliced seat used to present. Without
    // this the directive-only tail answers `true` on every continuation and
    // `JACK_THINK_POLICY=adaptive` is inert again (#680).
    let mut end = messages.len();
    while end > 0 {
        let candidate = &messages[end - 1];
        if is_harness_frame_message(candidate) || is_reseat_frame_message(candidate) {
            end -= 1;
            continue;
        }
        break;
    }
    let messages = &messages[..end];
    // The model's reply is always answered by a trailing user-role message (tool results, the
    // user's own words, a meta report, or a `[deliver]` line). No trailing user message means the
    // first round of a run, or a shape this function does not recognise.
    let Some(last) = messages.last() else {
        return true;
    };
    if last.role != Role::User {
        return true;
    }
    // #615 may still splice its `<response-language>` directive beside a tool result (the shape
    // the pre-#431 assembly produced), so the block filter stays as well. The directive is a
    // silent instruction about HOW to answer, so it is transparent here. Without this the
    // continuation carries two blocks, falls straight through the shape test below, and answers
    // `true` — which leaves `JACK_THINK_POLICY=adaptive` inert in every session that states a
    // response language. That is the ordinary case, not an edge one, so the policy was doing
    // nothing at all (#680).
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
    //
    // #810: the assistant round is NOT always one row back. `Agent::append_volatile_sections`
    // splices the per-call preamble frames (the deferred-tools stubs, the live-teammate roster)
    // BETWEEN the assistant round and the tool result, so a fixed `len - 2` lands on a preamble row
    // — role `User` — and the shape test bailed out `true` at the role guard below. The frames are
    // stepped over to reach the round that actually issued the call.
    let Some(assistant) = messages[..messages.len() - 1]
        .iter()
        .rev()
        .find(|message| !is_preamble_only(message))
    else {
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
    use jack_provider::Origin;

    fn user_text(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: false,
            origin: Origin::Legacy,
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
            origin: Origin::Legacy,
        }
    }

    fn results(blocks: Vec<ContentBlock>) -> Message {
        Message {
            role: Role::User,
            content: blocks,
            is_meta: false,
            origin: Origin::Legacy,
        }
    }

    /// A harness-written meta row (#810) — the shape the per-call preamble rides in.
    fn meta_text(text: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
            is_meta: true,
            origin: Origin::Legacy,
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

    /// #661: `budget` resolves, is NOT mistaken for `adaptive`, and every listed mode has an arm.
    ///
    /// The last assert is the one that catches the failure mode rule 2 of the design names: a name
    /// added to `THINK_POLICY_MODES` whose arm is missing fails open to `Off` WITH a warning, so it
    /// looks like a policy that silently does nothing. Asserting the whole list resolves cleanly
    /// makes that an unpushed branch rather than a deployment surprise.
    #[test]
    fn budget_resolves_and_is_not_adaptive() {
        for written in ["budget", "  budget  ", "budget\n"] {
            assert_eq!(
                ThinkPolicy::resolve(Some(written)),
                (ThinkPolicy::Budget(BUDGET_EFFORT), None),
                "{written:?} must resolve to Budget with no warning, at the default cap"
            );
        }
        assert_ne!(
            ThinkPolicy::resolve(Some("budget")),
            ThinkPolicy::resolve(Some("adaptive")),
            "the two modes differ in what they send, so the enum must not collapse them"
        );
        // Every listed mode has a real arm: none of them may resolve to Off-with-a-warning.
        for mode in THINK_POLICY_MODES {
            let (policy, warning) = ThinkPolicy::resolve(Some(mode));
            assert_ne!(
                policy,
                ThinkPolicy::Off,
                "mode {mode:?} is listed in THINK_POLICY_MODES but has no arm"
            );
            assert_eq!(
                warning, None,
                "mode {mode:?} must resolve without a warning"
            );
        }
    }

    /// The fail-safe direction is unchanged by the new mode: saying nothing (or saying nonsense)
    /// still leaves the session exactly as the shipped path had it.
    #[test]
    fn budget_does_not_change_what_an_unset_or_blank_value_does() {
        for unset in [None, Some(""), Some("   ")] {
            assert_eq!(
                ThinkPolicy::resolve(unset),
                (ThinkPolicy::Off, None),
                "the new mode must not make an unset switch resolve to Budget"
            );
        }
    }

    /// #661: the cap is stated ONLY on the routine round of a wire that can honour it, at the level
    /// the run resolved. All four arms of the predicate are asserted, because each one is
    /// load-bearing: the first two are the policy, the second two are the guard that keeps a wire
    /// which cannot honour the hint from being asked differently for nothing.
    #[test]
    fn the_capped_effort_applies_only_to_a_routine_round_on_a_capable_wire() {
        assert_eq!(
            capped_effort(true, true, BUDGET_EFFORT),
            Some(BUDGET_EFFORT),
            "a routine round on a capable wire states the run's cap"
        );
        assert_eq!(
            capped_effort(false, true, BUDGET_EFFORT),
            None,
            "every other round keeps the full session budget"
        );
        assert_eq!(
            capped_effort(true, false, BUDGET_EFFORT),
            None,
            "a wire that cannot honour a per-call effort must be sent today's request"
        );
        assert_eq!(capped_effort(false, false, BUDGET_EFFORT), None);
        // The rung itself: `low` is the measured value (496 -> 355 completion tokens), and it is
        // the same vocabulary `--effort` and `CallOptions::effort` already use.
        assert_eq!(BUDGET_EFFORT, "low");
    }

    /// #661: an operator-declared cap reaches the wire INSTEAD of the default, and the predicate
    /// says so verbatim — it is a parameter, not a constant read inside, so a resolved level is
    /// what goes out and nothing re-derives it.
    #[test]
    fn a_declared_cap_replaces_the_default_on_the_routine_round() {
        let (level, warning) = resolve_budget_effort(Some("medium"));
        assert_eq!(warning, None, "a valid level resolves without a warning");
        assert_eq!(level, "medium");
        assert_eq!(
            capped_effort(true, true, level),
            Some("medium"),
            "the routine round states the level the operator declared"
        );
        // And the guard is unchanged by the level: a non-routine round states nothing whatever the
        // cap says. This is the half a "cap is configurable" change is most likely to break —
        // widening the cap must not widen WHICH rounds it applies to.
        for cap in BUDGET_EFFORT_LEVELS.iter().copied() {
            assert_eq!(
                capped_effort(false, true, cap),
                None,
                "cap `{cap}` must not reach a round that is not routine"
            );
        }
    }

    /// #661: every accepted spelling resolves to a `&'static str` from
    /// [`BUDGET_EFFORT_LEVELS`] — the guarantee that lets the wire field stay static — while an
    /// unset, blank or unrecognised value keeps the measured default.
    ///
    /// The unrecognised arm is the load-bearing one: the cap is a cost lever, so a typo must leave
    /// the run on the rung the measurement covers rather than silently sending a level nobody
    /// measured on exactly the rounds the lever exists for.
    #[test]
    fn the_cap_resolves_to_a_measured_level_and_fails_safe() {
        for unset in [None, Some(""), Some("   ")] {
            assert_eq!(
                resolve_budget_effort(unset),
                (BUDGET_EFFORT, None),
                "saying nothing keeps the measured rung, silently"
            );
        }
        for level in BUDGET_EFFORT_LEVELS.iter().copied() {
            assert_eq!(
                resolve_budget_effort(Some(level)),
                (level, None),
                "{level:?} is an accepted level and must resolve without a warning"
            );
            let upper = level.to_uppercase();
            assert_eq!(
                resolve_budget_effort(Some(upper.as_str())),
                (level, None),
                "{level:?} is case-insensitive, as every other JACK_ knob is"
            );
        }
        // `xhigh` is the wire's spelling of the same rung `--effort` calls `max`. An operator
        // copying it has asked for the top rung, not made a typo.
        assert_eq!(
            resolve_budget_effort(Some("xhigh")),
            ("max", None),
            "the wire's own spelling maps onto the top rung"
        );
        let (level, warning) = resolve_budget_effort(Some("lo"));
        assert_eq!(
            level, BUDGET_EFFORT,
            "a typo keeps the default rather than sending an unmeasured level"
        );
        let warning = warning.expect("a typo is announced, never silent");
        assert!(
            warning.contains("lo"),
            "the warning names the value: {warning}"
        );
        assert!(
            warning.contains("low") && warning.contains("medium"),
            "and names the valid set so the fix is in the message: {warning}"
        );
    }

    /// #661: the policy carries its cap, so `resolve` states the default and `Budget` can never be
    /// held without a level — the two are one value, which is why nothing can drift.
    #[test]
    fn the_budget_policy_carries_the_default_cap_unless_the_environment_says_otherwise() {
        assert_eq!(
            ThinkPolicy::resolve(Some("budget")),
            (ThinkPolicy::Budget(BUDGET_EFFORT), None),
            "resolution states the measured rung, so a caller resolving the policy alone is safe"
        );
        // The other modes carry no level at all: they read no second key, so their behaviour cannot
        // depend on an environment variable they never use.
        assert_eq!(
            ThinkPolicy::resolve(Some("adaptive")),
            (ThinkPolicy::Adaptive, None)
        );
        assert_eq!(ThinkPolicy::resolve(None), (ThinkPolicy::Off, None));
    }

    /// The classifier `budget` relies on is the ADAPTIVE one, verbatim: a second classifier that
    /// agreed today would drift tomorrow. This pins the direction of the reuse — flipping the
    /// classifier's answer flips the cap, with no third notion of "routine" in between.
    #[test]
    fn the_routine_round_is_the_adaptive_classifier_s_false_answer() {
        let routine = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result()]),
        ];
        assert_eq!(
            capped_effort(!wants_thinking(&routine), true, BUDGET_EFFORT),
            Some("low")
        );
        let must_diagnose = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![error_result()]),
        ];
        assert_eq!(
            capped_effort(!wants_thinking(&must_diagnose), true, BUDGET_EFFORT),
            None,
            "a failed call is NOT routine, so it keeps the full budget"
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
                origin: Origin::Legacy,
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
    /// Measured on an arm64 CI host at `0ed5cb571`: with a response language configured, every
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

    /// #431: the directive as its OWN trailing message — the seat the assembly now pushes.
    ///
    /// The spliced-seat test above covers a frame riding beside a tool result. This is the shape
    /// the assembly actually produces: a directive-only trailing message, with the round it
    /// describes one message further back. Without the peel the classifier sees a "trailing user
    /// message" that is not a tool result at all, answers ON, and `adaptive` is inert again.
    #[test]
    fn a_standalone_trailing_directive_message_still_does_not_reason() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result()]),
            Message {
                role: Role::User,
                content: vec![language_directive()],
                is_meta: true,
                origin: Origin::Legacy,
            },
        ];
        assert!(
            !wants_thinking(&messages),
            "the #615 directive's own trailing message is the harness's frame and must be \
             transparent: peeking past it is what keeps JACK_THINK_POLICY=adaptive working in a \
             session that states a response language"
        );
    }

    /// #810: the #431-part-2 shape — the per-call preamble frames SPLICED between the assistant
    /// round and the tool result — is the one the assembly really produces for a continuation.
    ///
    /// `Agent::append_volatile_sections` inserts them above a trailing ask, so the assistant round
    /// is not one row back and the fixed `len - 2` lookup landed on a preamble row and answered ON.
    /// This is the unit-level twin of the feature-gates RED on
    /// `think_adaptive_language_off_on_the_continuation_through_the_shipped_binary`.
    #[test]
    fn preamble_frames_between_the_round_and_its_result_still_do_not_reason() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            meta_text("<available-deferred-tools>\n- web_search (args: q) — Search.\n</available-deferred-tools>"),
            meta_text("<teammates>\n- child-1 · Explore · reading\n</teammates>"),
            results(vec![ok_result()]),
        ];
        assert!(
            !wants_thinking(&messages),
            "the stub block and the roster are catalogue and status, not something to weigh: a \
             continuation that carries them is still the mechanical follow-up"
        );
    }

    /// #810: the shape the instrumented #680 witness ACTUALLY produced — the re-seated standing ask
    /// sits BETWEEN the tool result and the trailing directive.
    ///
    /// [`RESEAT_FRAME_PREFIX`]: the re-seat row repeats an ask that was already delivered, so
    /// re-shown is not re-asked and the continuation behind it is still the mechanical follow-up.
    /// It is deliberately not `is_meta`, so the frame peel alone stepped over it, landed on a User
    /// text row, called the shape unrecognised and answered ON.
    #[test]
    fn a_reseated_standing_ask_after_the_result_still_does_not_reason() {
        let reseat = Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text {
                    text: format!(
                        "{RESEAT_FRAME_PREFIX}, re-seated by the harness so it stays in view."
                    ),
                },
                ContentBlock::Text {
                    text: "do the task".into(),
                },
            ],
            is_meta: false,
            origin: Origin::Legacy,
        };
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result()]),
            reseat,
            Message {
                role: Role::User,
                content: vec![language_directive()],
                is_meta: true,
                origin: Origin::Legacy,
            },
        ];
        assert!(
            !wants_thinking(&messages),
            "a re-seated ask is re-shown, not re-asked, and the directive is a frame: this is the \
             ordinary continuation and must state `disabled` or adaptive is inert again (#810)"
        );
    }

    /// #810: only the harness's OWN wording is transparent. A user turn that merely spells
    /// `[harness]` on its own line is still the user speaking, and keeps reasoning on.
    #[test]
    fn an_operator_line_that_only_spells_the_harness_tag_is_not_reseat() {
        assert!(!is_reseat_frame_message(&Message {
            role: Role::User,
            content: vec![
                ContentBlock::Text {
                    text: "[harness] please explain the trace".into()
                },
                ContentBlock::Text {
                    text: "and the second half".into()
                },
            ],
            is_meta: false,
            origin: Origin::Legacy,
        }));
        // The frame with no ask behind it is not a re-seat either.
        assert!(!is_reseat_frame_message(&Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: format!("{RESEAT_FRAME_PREFIX}."),
            }],
            is_meta: false,
            origin: Origin::Legacy,
        }));
    }

    /// #810: the frames are transparent, not a licence. The two things beside a result that DO
    /// change the round must keep reasoning on.
    #[test]
    fn a_deliver_steer_beside_the_frames_still_reasons() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            meta_text("<teammates>\n- child-1 · Explore\n</teammates>"),
            results(vec![
                ok_result(),
                ContentBlock::Text {
                    text: "[deliver] also send the summary".into(),
                },
            ]),
        ];
        assert!(
            wants_thinking(&messages),
            "a [deliver] steer is the operator's intent and must not be swallowed with the frames"
        );
    }

    /// #810: the predicate is the harness's own closed tag pair, both ends — a round whose text
    /// merely mentions a tag is not the frame.
    #[test]
    fn only_a_closed_preamble_frame_is_transparent() {
        assert!(is_volatile_preamble("<teammates>\n- a\n</teammates>"));
        assert!(is_volatile_preamble(
            "  <available-deferred-tools>\n- a\n</available-deferred-tools>\n"
        ));
        assert!(!is_volatile_preamble("<teammates>\n- a"));
        assert!(!is_volatile_preamble("ask the teammates about it"));
        assert!(!is_volatile_preamble("`<teammates>` is a tag I saw"));
    }

    /// #525: the operator's own words are weighed even when spelled like the frame.
    ///
    /// The peel used to decide by text shape alone, so an operator message that happens to be a
    /// closed `<response-language>` block was treated as the harness's directive and set aside.
    /// Provenance — `is_meta`, which the harness sets and an operator message never carries — is
    /// what must decide.
    #[test]
    fn an_operator_message_shaped_like_the_frame_is_not_peeled() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result()]),
            Message {
                role: Role::User,
                content: vec![language_directive()],
                is_meta: false,
                origin: Origin::Legacy,
            },
        ];
        assert!(
            wants_thinking(&messages),
            "an operator message is text to weigh even when it is an exact closed frame: the peel \
             keys on provenance, not on spelling"
        );
    }

    /// #525: `is_meta` alone cannot identify the frame — a hook's `additionalContext` is `is_meta`
    /// too (`agent.rs` pushes it that way), and its text is whatever the hook printed.
    #[test]
    fn a_meta_message_that_only_mimics_the_frame_is_not_peeled() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![ok_result()]),
            Message {
                role: Role::User,
                content: vec![ContentBlock::Text {
                    text: "<response-language>\nChinese\n</response-language>".into(),
                }],
                is_meta: true,
                origin: Origin::Legacy,
            },
        ];
        assert!(
            wants_thinking(&messages),
            "a closed tag pair the harness never wrote is text to weigh, even on a meta message"
        );
    }

    /// The peel goes past the frame only: a failure underneath it still reasons.
    #[test]
    fn a_standalone_trailing_directive_does_not_mask_a_failure() {
        let messages = vec![
            user_text("do the task"),
            assistant_calling(&["Bash"]),
            results(vec![error_result()]),
            Message {
                role: Role::User,
                content: vec![language_directive()],
                is_meta: true,
                origin: Origin::Legacy,
            },
        ];
        assert!(
            wants_thinking(&messages),
            "peeling the directive's own message must not hide the failed call beneath it"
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
