//! #417 slice 2: a reply whose text is **only** tool-call markers is not a final answer.
//!
//! The recorded response (read-only evidence, lane J2, session 11202186, build g86a69197) was the
//! whole reply `\n</ invoke>\n</calls>`: the model spelled a call in plain text, with a space in
//! the close tag and the short `calls` wrapper — a vocabulary #398's parser does not recognise — so
//! the loop stored it and ended the turn as if it were the answer.
//!
//! The fix retries the model ONCE, never stores or shows the marker text, and logs the event
//! through the existing `jack_provider` debug sink (a no-op unless `--debug` installed one). Both
//! tests drive the real loop through the stub provider; the positive case asserts the debug line
//! at the sink, and the negative case pins "once" so the retry cannot become a loop.

use std::sync::{Arc, Mutex};

use jack_core::testing::{SharedStub, StubProvider};
use jack_core::{Agent, AgentConfig, TurnOutcome, TurnVerdict};
use jack_provider::{ContentBlock, Event, Message, Origin, Quirks, Role, StopReason};

/// The recorded reply, verbatim.
const RECORDED_REPLY: &str = "\n</ invoke>\n</calls>";

/// #417 occurrence 1, byte-for-byte from the issue body (session `4d2a2f45`, build `g9b657897`).
///
/// Two properties the occurrence-2 reply above does not have: the namespace is spelled between
/// U+FF5C fullwidth bars, and the `<parameter>` **body holds prose** — so neither the ASCII name
/// scan nor a "whitespace-only body" rule can see it. The model narrated a cancelled call.
const RECORDED_REPLY_FF5C: &str =
    "<\u{FF5C}DSML\u{FF5C} parameter name=\"cancel\" string=\"true\">\
     The user interrupted the tool calls.</\u{FF5C}DSML\u{FF5C} parameter>\n\
     </\u{FF5C}DSML\u{FF5C} invoke>\n\
     </\u{FF5C}DSML\u{FF5C} calls>";

fn user(text: &str) -> Message {
    Message {
        role: Role::User,
        content: vec![ContentBlock::Text { text: text.into() }],
        is_meta: false,
        origin: Origin::Operator,
    }
}

fn text_turn(text: &str) -> Vec<Event> {
    vec![
        Event::TextDelta { text: text.into() },
        Event::MessageStop {
            stop_reason: StopReason::EndTurn,
        },
    ]
}

/// The process-wide `--debug` sink: the line is asserted where it is emitted, not inferred.
#[derive(Default)]
struct LineRecorder(Mutex<Vec<String>>);

impl jack_provider::debug::DebugSink for LineRecorder {
    fn log(&self, message: &str) {
        self.0.lock().unwrap().push(message.to_string());
    }
}

impl LineRecorder {
    fn lines(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

/// The one debug sink for this test binary.
///
/// `debug::install` is process-wide and first-wins, so two tests each installing their own sink
/// makes whichever runs second fail to install (and see nothing). Both tests share this sink and
/// assert on the line shape they themselves emit.
fn debug_sink() -> Arc<LineRecorder> {
    static SINK: std::sync::OnceLock<Arc<LineRecorder>> = std::sync::OnceLock::new();
    SINK.get_or_init(|| {
        let sink = Arc::new(LineRecorder::default());
        assert!(
            jack_provider::debug::install(sink.clone()),
            "the test binary installs the debug sink once"
        );
        sink
    })
    .clone()
}

/// Every text block stored anywhere in the transcript.
fn stored_text(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn last_assistant_text(messages: &[Message]) -> String {
    messages
        .iter()
        .rev()
        .find(|message| message.role == Role::Assistant)
        .map(|message| {
            message
                .content
                .iter()
                .filter_map(|block| match block {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn a_marker_only_reply_is_retried_once_and_never_shown() {
    let sink = debug_sink();
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn(RECORDED_REPLY))
            .with_script(text_turn("ZZ-ANSWER")),
    );
    let agent = Agent::new(Box::new(stub.clone()), AgentConfig::default());

    let result = agent
        .run(vec![user("what is the bug?")])
        .await
        .expect("the turn completes");

    assert_eq!(result.turns, 2, "exactly one retry, never a loop");
    assert_eq!(stub.requests().len(), 2, "the retry reaches the model");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    // The retry is harness feedback, marked meta — never the user's words (#228).
    let meta_text: String = result
        .messages
        .iter()
        .filter(|message| message.is_meta)
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        meta_text.contains("[tool-markup]"),
        "the retry note is visible in the transcript: {meta_text:?}"
    );

    // The recorded marker text is nowhere in the transcript: it is not stored and not shown.
    for text in stored_text(&result.messages) {
        assert!(
            !text.contains("</") && !text.contains("invoke") && !text.contains("calls"),
            "marker text leaked into the transcript: {text:?}"
        );
    }
    assert_eq!(
        last_assistant_text(&result.messages),
        "ZZ-ANSWER",
        "the user is shown the retried answer"
    );
    assert_eq!(result.verdict("some-model"), TurnVerdict::Success);

    // The event is logged through the existing sink, for post-mortem under --debug.
    let log = sink.lines().join("\n");
    assert!(
        log.contains("narrated-tool-markers") && log.contains("action=retry"),
        "the marker event must be logged, got {log:?}"
    );
}

#[tokio::test]
async fn the_first_recorded_occurrence_is_retried_once_and_never_shown() {
    let sink = debug_sink();
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn(RECORDED_REPLY_FF5C))
            .with_script(text_turn("ZZ-ANSWER")),
    );
    let agent = Agent::new(Box::new(stub.clone()), AgentConfig::default());

    let result = agent
        .run(vec![user("what is the bug?")])
        .await
        .expect("the turn completes");

    assert_eq!(result.turns, 2, "exactly one retry, never a loop");
    assert_eq!(stub.requests().len(), 2, "the retry reaches the model");
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    // Neither the bars nor the namespace name survives into the transcript.
    for text in stored_text(&result.messages) {
        assert!(
            !text.contains('\u{FF5C}') && !text.contains("DSML"),
            "marker text leaked into the transcript: {text:?}"
        );
    }
    assert_eq!(
        last_assistant_text(&result.messages),
        "ZZ-ANSWER",
        "the user is shown the retried answer"
    );

    let log = sink.lines().join("\n");
    assert!(
        log.contains("narrated-tool-markers") && log.contains("action=retry"),
        "the marker event must be logged, got {log:?}"
    );
}

#[tokio::test]
async fn a_second_marker_only_reply_is_not_a_success_and_is_never_shown() {
    let sink = debug_sink();
    let stub = SharedStub::new(
        StubProvider::new(Quirks::VANILLA)
            .with_script(text_turn(RECORDED_REPLY))
            .with_script(text_turn("</calls>")),
    );
    let agent = Agent::new(Box::new(stub.clone()), AgentConfig::default());

    let result = agent
        .run(vec![user("what is the bug?")])
        .await
        .expect("the turn completes");

    assert_eq!(
        result.turns, 2,
        "the retry budget is exactly one model call"
    );
    assert_eq!(stub.requests().len(), 2);
    assert_eq!(result.outcome, TurnOutcome::EndTurn);

    // The second marker reply is not surfaced either; the turn is named as no answer.
    assert_eq!(
        last_assistant_text(&result.messages).trim(),
        "",
        "no marker text is shown"
    );
    let verdict = result.verdict("some-model");
    assert_ne!(verdict, TurnVerdict::Success);
    assert_ne!(verdict.subtype(), "success");
    assert_ne!(verdict.exit_code(), 0);

    let log = sink.lines().join("\n");
    assert!(
        log.contains("narrated-tool-markers") && log.contains("action=end"),
        "the give-up must be logged, got {log:?}"
    );
}
