//! The headless renderer: the `Ui` used by `jack -p` and by tests.
//!
//! It is the reason the core is never blocked on the terminal UI (§6.3). It renders
//! [`UiEvent`]s to stdout and never waits for a human: input comes from a scripted
//! queue, and permission is answered from policy.

use crate::{InputEvent, PermissionDecision, PermissionRequest, Ui, UiEvent};
use async_trait::async_trait;
use std::io::{self, Write};
use std::sync::Mutex;

/// How a [`HeadlessUi`] serializes events to stdout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// Human-readable text: assistant deltas stream verbatim, other events as one-liners.
    #[default]
    Text,
    /// One JSON object per line (`--output-format stream-json`, §4.5). Every
    /// [`UiEvent`] is emitted as its tagged-serde encoding.
    StreamJson,
}

/// Default policy for [`HeadlessUi`] when a permission request arrives and there is no
/// live human to ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HeadlessPermission {
    /// Answer every request with `Deny`. The safe default for a non-interactive run.
    #[default]
    DenyAll,
    /// Answer every request with `Allow`. Callers opt into this only after their own
    /// policy layer has already cleared the call.
    AllowAll,
}

/// A non-interactive [`Ui`]: renders to stdout, pulls input from a scripted queue,
/// answers permission from a fixed policy.
///
/// Cloning is not provided; `core` holds it as `Arc<HeadlessUi>`. Internal state is
/// behind a `Mutex`, so the `&self` methods are safe to call concurrently.
pub struct HeadlessUi {
    format: OutputFormat,
    permission: HeadlessPermission,
    /// Scripted inputs, consumed front-to-back. When empty, [`Ui::next_input`] returns
    /// [`InputEvent::Quit`] — i.e. "no more prompts", which ends a `-p` run cleanly.
    inputs: Mutex<Vec<InputEvent>>,
    /// A sink for the rendered bytes; defaults to stdout, overridable for tests.
    out: Mutex<Box<dyn Write + Send>>,
}

impl HeadlessUi {
    /// A headless renderer writing to stdout in the given format, denying all
    /// permission requests, with no scripted input.
    pub fn new(format: OutputFormat) -> Self {
        Self {
            format,
            permission: HeadlessPermission::DenyAll,
            inputs: Mutex::new(Vec::new()),
            out: Mutex::new(Box::new(io::stdout())),
        }
    }

    /// Set the fallback permission policy (builder style).
    pub fn with_permission(mut self, permission: HeadlessPermission) -> Self {
        self.permission = permission;
        self
    }

    /// Queue input events to be returned by successive [`Ui::next_input`] calls
    /// (builder style). Used to drive replay/scripted sessions in tests.
    pub fn with_inputs(mut self, inputs: Vec<InputEvent>) -> Self {
        self.inputs = Mutex::new(inputs);
        self
    }

    /// Redirect rendered output to an arbitrary sink (builder style). Intended for
    /// tests, which assert on the captured bytes.
    pub fn with_sink<W: Write + Send + 'static>(mut self, sink: W) -> Self {
        self.out = Mutex::new(Box::new(sink));
        self
    }

    fn render(&self, event: &UiEvent) -> io::Result<()> {
        let mut out = self.out.lock().unwrap();
        match self.format {
            OutputFormat::StreamJson => {
                serde_json::to_writer(&mut *out, event).map_err(io::Error::other)?;
                out.write_all(b"\n")?;
            }
            OutputFormat::Text => match event {
                UiEvent::AssistantTextDelta { text, .. } => {
                    out.write_all(text.as_bytes())?;
                }
                UiEvent::AssistantTextDone { .. } => {
                    out.write_all(b"\n")?;
                }
                UiEvent::ToolCallRequested { name, .. } => {
                    writeln!(out, "\n[tool] {name}")?;
                }
                UiEvent::ToolCallFinished { outcome, .. } => {
                    writeln!(out, "[tool result] {}", summarize(outcome))?;
                }
                UiEvent::Notice { message, .. } => {
                    writeln!(out, "[note] {message}")?;
                }
                UiEvent::Error { message } => {
                    writeln!(out, "[error] {message}")?;
                }
                UiEvent::TurnFinished { stop_reason, .. } => {
                    writeln!(out, "[turn ended: {stop_reason:?}]")?;
                }
                UiEvent::TurnStarted { .. } | UiEvent::ToolCallStarted { .. } => {}
            },
        }
        out.flush()
    }
}

fn summarize(outcome: &crate::ToolOutcome) -> String {
    use crate::ToolOutcome::*;
    match outcome {
        Ok { content, .. } => content.clone(),
        Error { message } => format!("error: {message}"),
        Denied { reason } => format!("denied: {reason}"),
    }
}

#[async_trait]
impl Ui for HeadlessUi {
    async fn emit(&self, event: UiEvent) {
        // Rendering is best-effort at this layer: if stdout is gone, we do not tear
        // down the turn. A renderer that needs to react to a broken sink can override.
        let _ = self.render(&event);
    }

    async fn next_input(&self) -> InputEvent {
        let mut q = self.inputs.lock().unwrap();
        if q.is_empty() {
            InputEvent::Quit
        } else {
            q.remove(0)
        }
    }

    async fn request_permission(&self, request: PermissionRequest) -> PermissionDecision {
        match self.permission {
            HeadlessPermission::AllowAll => PermissionDecision::AllowAlways,
            HeadlessPermission::DenyAll => PermissionDecision::Deny {
                feedback: Some(format!(
                    "headless run cannot ask for permission to use `{}`",
                    request.tool
                )),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StopReason, ToolOutcome};
    use serde_json::json;
    use std::sync::{Arc, Mutex};

    /// A `Write` sink that records everything, so tests can inspect rendered bytes.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn capture(ui: HeadlessUi) -> (Arc<Mutex<Vec<u8>>>, HeadlessUi) {
        let cap = Capture::default();
        (cap.0.clone(), ui.with_sink(cap))
    }

    #[tokio::test]
    // Acceptance (#18): the headless impl drives one full turn with no terminal attached —
    // no TTY, no interactive input, output captured to a buffer.
    async fn headless_drives_one_turn_with_no_terminal() {
        let (buf, ui) = capture(HeadlessUi::new(OutputFormat::Text));

        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "hello ".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "world".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "c1".into(),
            outcome: ToolOutcome::Ok {
                content: "42".into(),
                data: None,
            },
        })
        .await;
        ui.emit(UiEvent::TurnFinished {
            turn: 1,
            stop_reason: StopReason::EndTurn,
        })
        .await;

        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        assert!(text.contains("hello world\n"), "got: {text:?}");
        assert!(text.contains("[tool result] 42"), "got: {text:?}");
    }

    #[tokio::test]
    async fn json_format_is_one_object_per_line() {
        let (buf, ui) = capture(HeadlessUi::new(OutputFormat::StreamJson));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "c1".into(),
            name: "Bash".into(),
            input: json!({"command": "echo hi"}),
        })
        .await;

        let text = String::from_utf8(buf.lock().unwrap().clone()).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        let first: serde_json::Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(first["type"], "turn_started");
        let second: serde_json::Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(second["type"], "tool_call_requested");
        assert_eq!(second["name"], "Bash");
    }

    #[tokio::test]
    async fn empty_input_queue_quits() {
        let ui = HeadlessUi::new(OutputFormat::Text);
        assert_eq!(ui.next_input().await, InputEvent::Quit);
    }

    #[tokio::test]
    async fn scripted_input_is_consumed_in_order() {
        let ui = HeadlessUi::new(OutputFormat::Text).with_inputs(vec![
            InputEvent::Submit {
                text: "do this".into(),
            },
            InputEvent::Interrupt,
        ]);
        assert_eq!(
            ui.next_input().await,
            InputEvent::Submit {
                text: "do this".into()
            }
        );
        assert_eq!(ui.next_input().await, InputEvent::Interrupt);
        assert_eq!(ui.next_input().await, InputEvent::Quit);
    }

    #[tokio::test]
    async fn default_permission_is_deny() {
        let ui = HeadlessUi::new(OutputFormat::Text);
        let d = ui
            .request_permission(PermissionRequest {
                call_id: "c1".into(),
                tool: "Bash".into(),
                input: json!({"command": "rm -rf /"}),
                reason: "no matching allow rule".into(),
            })
            .await;
        assert!(matches!(d, PermissionDecision::Deny { .. }));
    }
}
