//! The ratatui [`Ui`] implementation — the interactive terminal renderer (issue #73).
//!
//! ## Status: a contract-first **shell**, not parity
//!
//! This is the first slice of plan §7 **M5 (TUI parity)**: a minimal `TuiUi` that renders
//! [`UiEvent`]s to a terminal — **streaming assistant text first**, plus a status line. It is
//! gated behind the off-by-default **`tui`** feature (the terminal stack is heavy, so the
//! default workspace build stays lean — same pattern as the other gated deps).
//!
//! Parity is graded against `docs/spec/tui/interactive.md` (**#72**), which is **not yet pinned**
//! (it needs a PTY capture harness). So nothing here claims parity: the pane layout, keybindings,
//! diffs, permission dialogs, model picker, and status-line contents are **not reproduced** yet.
//! They land in #73–#77 as #72 observes each behavior. What this shell *does* establish is the
//! wiring: `UiEvent` → ratatui draw, over the same [`Ui`] seam `jack-core` already drives.

use crate::{InputEvent, PermissionDecision, PermissionRequest, Ui, UiEvent};
use async_trait::async_trait;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Layout};
use ratatui::widgets::{Block, Paragraph, Wrap};
use ratatui::Terminal;
use std::io::Stdout;
use std::sync::Mutex;

/// The interactive renderer: a transcript pane over a one-line status bar.
///
/// Generic over the ratatui [`Backend`] so it can drive the real terminal
/// ([`CrosstermBackend`], via [`TuiUi::crossterm`]) or an in-memory [`ratatui::backend::TestBackend`]
/// in tests.
pub struct TuiUi<B: Backend> {
    terminal: Mutex<Terminal<B>>,
    /// The scrollback transcript: one entry per rendered line (assistant text accumulates).
    transcript: Mutex<Vec<String>>,
    /// The status line (turn / stop reason, for now).
    status: Mutex<String>,
}

impl<B: Backend> TuiUi<B> {
    /// A renderer drawing to `backend`.
    pub fn new(backend: B) -> Self {
        let terminal = Terminal::new(backend).expect("terminal init");
        Self {
            terminal: Mutex::new(terminal),
            transcript: Mutex::new(Vec::new()),
            status: Mutex::new(String::new()),
        }
    }

    /// Append a fresh line to the transcript.
    fn push_line(&self, line: impl Into<String>) {
        self.transcript.lock().unwrap().push(line.into());
    }

    /// Append streamed text to the current (last) line, opening one if the transcript is empty.
    fn push_text(&self, text: &str) {
        let mut t = self.transcript.lock().unwrap();
        match t.last_mut() {
            Some(last) => last.push_str(text),
            None => t.push(text.to_string()),
        }
    }

    fn set_status(&self, status: impl Into<String>) {
        *self.status.lock().unwrap() = status.into();
    }

    /// Redraw the frame: transcript pane (`Min(1)`) above a one-line status bar.
    fn draw(&self) {
        let mut term = self.terminal.lock().unwrap();
        let transcript = self.transcript.lock().unwrap().join("\n");
        let status = self.status.lock().unwrap().clone();
        let _ = term.draw(|f| {
            let chunks =
                Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(f.area());
            let body = Paragraph::new(transcript)
                .wrap(Wrap { trim: false })
                .block(Block::bordered().title("jack"));
            f.render_widget(body, chunks[0]);
            f.render_widget(Paragraph::new(status), chunks[1]);
        });
    }
}

impl TuiUi<CrosstermBackend<Stdout>> {
    /// Attach to the real terminal via the crossterm backend.
    pub fn crossterm() -> std::io::Result<Self> {
        Ok(Self::new(CrosstermBackend::new(std::io::stdout())))
    }
}

/// A short single-line rendering of a tool outcome.
fn summarize(outcome: &crate::ToolOutcome) -> String {
    use crate::ToolOutcome;
    match outcome {
        ToolOutcome::Ok { content, .. } => content.lines().next().unwrap_or("").to_string(),
        ToolOutcome::Error { message } => format!("error: {message}"),
        ToolOutcome::Denied { reason } => format!("denied: {reason}"),
    }
}

#[async_trait]
impl<B: Backend + Send> Ui for TuiUi<B> {
    async fn emit(&self, event: UiEvent) {
        match event {
            UiEvent::TurnStarted { turn } => self.set_status(format!("turn {turn}")),
            UiEvent::AssistantTextDelta { text, .. } => self.push_text(&text),
            UiEvent::AssistantTextDone { .. } => self.push_line(String::new()),
            UiEvent::ToolCallRequested { name, .. } => self.push_line(format!("[tool] {name}")),
            UiEvent::ToolCallStarted { .. } => {}
            UiEvent::ToolCallFinished { outcome, .. } => {
                self.push_line(format!("[tool result] {}", summarize(&outcome)));
            }
            UiEvent::Notice { message, .. } => self.push_line(format!("[note] {message}")),
            UiEvent::Error { message } => self.push_line(format!("[error] {message}")),
            UiEvent::TurnFinished { stop_reason, .. } => {
                self.set_status(format!("{stop_reason:?}"));
            }
            UiEvent::RunResult { .. } => {}
        }
        self.draw();
    }

    async fn next_input(&self) -> InputEvent {
        // Keybinding handling lands with #77 (docs/spec/tui/interactive.md, #72). Until then the
        // shell does not read the terminal — it is a renderer, not yet an input loop.
        InputEvent::Quit
    }

    async fn request_permission(&self, _request: PermissionRequest) -> PermissionDecision {
        // Permission dialogs land with #75. Deny by default (fail-closed) until then.
        PermissionDecision::Deny {
            feedback: Some("tui: permission dialogs land in #75".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    /// The current frame as text (one string per terminal row) — reads the `TestBackend` buffer
    /// directly (the generic `Backend` trait exposes no `buffer()`; the concrete one does).
    fn frame(ui: &TuiUi<TestBackend>) -> String {
        ui.draw();
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[tokio::test]
    async fn streaming_text_renders_to_the_transcript() {
        let ui = TuiUi::new(TestBackend::new(50, 8));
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
        let text = frame(&ui);
        assert!(text.contains("hello world"), "frame=\n{text}");
        assert!(text.contains("turn 1"), "status line missing: \n{text}");
    }

    #[tokio::test]
    async fn tool_and_notice_lines_render() {
        let ui = TuiUi::new(TestBackend::new(60, 10));
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "c1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "echo hi"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "c1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "hi".into(),
                data: None,
            },
        })
        .await;
        ui.emit(UiEvent::Notice {
            level: crate::NoticeLevel::Info,
            message: "a note".into(),
        })
        .await;
        let text = frame(&ui);
        assert!(text.contains("[tool] Bash"), "frame=\n{text}");
        assert!(text.contains("[tool result] hi"), "frame=\n{text}");
        assert!(text.contains("[note] a note"), "frame=\n{text}");
    }
}
