//! The ratatui [`Ui`] implementation — the interactive terminal renderer (issues #73, #74).
//!
//! ## Status: a contract-first **shell**, not parity
//!
//! This is the M5 (plan §7 TUI parity) renderer: a `TuiUi` that renders [`UiEvent`]s to a
//! terminal — **streaming assistant text**, a **diff view** for Edit/Write results, and a status
//! line. It is gated behind the off-by-default **`tui`** feature (the terminal stack is heavy, so
//! the default workspace build stays lean — same pattern as the other gated deps).
//!
//! Parity is graded against `docs/spec/tui/interactive.md` (**#72**), which is **not yet pinned**
//! (it needs a PTY capture harness). So nothing here claims parity: pane layout, keybindings,
//! permission dialogs, model picker, and the exact diff/status presentation are **not reproduced**
//! yet. They land in #73–#77 as #72 observes each behavior.
//!
//! ## Diff view (#74)
//!
//! When a **tool result for `Edit`/`Write`** carries a `structuredPatch` (the shape pinned by
//! `docs/spec/tools/edit-write.md`: hunks of `{oldStart,oldLines,newStart,newLines,lines:[…]}`
//! whose `lines` are unified-diff lines prefixed `+`/`-`/` `), those lines are rendered with
//! **added = green, removed = red, context = default, `\ No newline` = dim** — the familiar
//! diff body. This is the TUI *presentation* of an already-observed shape; the exact colors/layout
//! are Jack's, pending #72.

use crate::{InputEvent, PermissionDecision, PermissionRequest, Ui, UiEvent};
use async_trait::async_trait;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};
use ratatui::Terminal;
use serde_json::Value;
use std::collections::HashMap;
use std::io::Stdout;
use std::sync::Mutex;

/// The interactive renderer: a transcript pane over a one-line status bar.
///
/// Generic over the ratatui [`Backend`] so it can drive the real terminal
/// ([`CrosstermBackend`], via [`TuiUi::crossterm`]) or an in-memory
/// [`ratatui::backend::TestBackend`] in tests.
pub struct TuiUi<B: Backend> {
    terminal: Mutex<Terminal<B>>,
    /// The scrollback transcript, as styled ratatui lines.
    transcript: Mutex<Vec<Line<'static>>>,
    /// The status line (turn / stop reason, for now).
    status: Mutex<String>,
    /// `call_id` → tool name, so a result can be rendered per tool (Edit/Write → a diff, #74).
    tool_names: Mutex<HashMap<String, String>>,
}

impl<B: Backend> TuiUi<B> {
    /// A renderer drawing to `backend`.
    pub fn new(backend: B) -> Self {
        let terminal = Terminal::new(backend).expect("terminal init");
        Self {
            terminal: Mutex::new(terminal),
            transcript: Mutex::new(Vec::new()),
            status: Mutex::new(String::new()),
            tool_names: Mutex::new(HashMap::new()),
        }
    }

    /// Append a fresh plain line.
    fn push_line(&self, line: impl Into<String>) {
        self.transcript
            .lock()
            .unwrap()
            .push(Line::from(line.into()));
    }

    /// Append a styled line.
    fn push_styled(&self, spans: Vec<Span<'static>>) {
        self.transcript.lock().unwrap().push(Line::from(spans));
    }

    /// Append streamed text to the current (last) line, opening one if the transcript is empty.
    fn push_text(&self, text: &str) {
        let mut t = self.transcript.lock().unwrap();
        match t.last_mut() {
            Some(last) => last.spans.push(Span::raw(text.to_string())),
            None => t.push(Line::from(text.to_string())),
        }
    }

    fn set_status(&self, status: impl Into<String>) {
        *self.status.lock().unwrap() = status.into();
    }

    /// Render one unified-diff line with add/remove/context styling (#74).
    fn push_diff_line(&self, line: &str) {
        let style = if line.starts_with('+') {
            Style::default().fg(Color::Green)
        } else if line.starts_with('-') {
            Style::default().fg(Color::Red)
        } else if line.starts_with('\\') {
            Style::default().fg(Color::DarkGray)
        } else {
            Style::default()
        };
        self.push_styled(vec![Span::styled(line.to_string(), style)]);
    }

    /// If `data` carries a `structuredPatch` (edit-write shape), render its hunks as diff lines.
    /// Returns whether anything was rendered.
    fn render_patch(&self, data: &Value) -> bool {
        let Some(hunks) = data.get("structuredPatch").and_then(Value::as_array) else {
            return false;
        };
        let mut any = false;
        for hunk in hunks {
            let Some(lines) = hunk.get("lines").and_then(Value::as_array) else {
                continue;
            };
            if let Some(old) = hunk.get("oldStart").and_then(Value::as_i64) {
                self.push_line(format!("@@ -{old} @@"));
            }
            for l in lines {
                if let Some(s) = l.as_str() {
                    self.push_diff_line(s);
                    any = true;
                }
            }
        }
        any
    }

    /// Redraw the frame: transcript pane (`Min(1)`) above a one-line status bar.
    fn draw(&self) {
        let mut term = self.terminal.lock().unwrap();
        let transcript = self.transcript.lock().unwrap().clone();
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
            UiEvent::ToolCallRequested { call_id, name, .. } => {
                self.tool_names
                    .lock()
                    .unwrap()
                    .insert(call_id, name.clone());
                self.push_line(format!("[tool] {name}"));
            }
            UiEvent::ToolCallStarted { .. } => {}
            UiEvent::ToolCallFinished {
                call_id, outcome, ..
            } => {
                let tool = self.tool_names.lock().unwrap().get(&call_id).cloned();
                let rendered_patch = match &outcome {
                    crate::ToolOutcome::Ok { data: Some(d), .. }
                        if matches!(tool.as_deref(), Some("Edit" | "Write")) =>
                    {
                        self.render_patch(d)
                    }
                    _ => false,
                };
                if !rendered_patch {
                    self.push_line(format!("[tool result] {}", summarize(&outcome)));
                }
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

    #[tokio::test]
    async fn edit_result_renders_a_diff_view() {
        // #74: an Edit result carrying a structuredPatch → +/- lines, not the plain summary.
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "e1".into(),
            name: "Edit".into(),
            input: serde_json::json!({}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "e1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "The file /x has been updated successfully.".into(),
                data: Some(serde_json::json!({
                    "structuredPatch": [{
                        "oldStart": 1, "oldLines": 1, "newStart": 1, "newLines": 1,
                        "lines": ["-alpha", "+overwrite", "\\ No newline at end of file"]
                    }]
                })),
            },
        })
        .await;
        let text = frame(&ui);
        assert!(text.contains("-alpha"), "diff missing removal: \n{text}");
        assert!(
            text.contains("+overwrite"),
            "diff missing addition: \n{text}"
        );
        assert!(
            !text.contains("[tool result] The file"),
            "the plain summary should be replaced by the diff: \n{text}"
        );
    }
}
