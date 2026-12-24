//! Per-tool-kind rendering for transcript tool rows (**T-23**).
//!
//! Before this module the transcript had **one** renderer for every tool: a `● Name(args)` header and
//! a capped block of raw result lines. The result of a `Grep` (a count plus filenames), a `TodoWrite`
//! (a checklist), a `Read` (file content with a line-number gutter) and an `Edit` (a diff) all went
//! through that same shape, so the kind was invisible in the transcript.
//!
//! This module is the dispatcher: [`ToolKind::from_name`] classifies a call, [`call_header`] shapes
//! the one-line request row, and [`result_rows`] maps the finished outcome to kind-specific rows.
//! It is **pure** — no ratatui, no terminal, no I/O — so the headless renderer, the ratatui
//! renderer and unit tests all drive the same dispatch (the headless-first rule: rendering is
//! event-driven, so it is testable without a pty).
//!
//! Styling is deliberately not decided here: rows carry a [`Tone`], and each renderer maps that to
//! its own palette (the TUI to ratatui colours, the headless sink to plain text).
//!
//! **The plan kind.** T-23's list names a `plan` kind. Jack has no `UiEvent::Plan` — a plan reaches
//! the transcript only through a tool: `TodoWrite` (the model's structured checklist) and
//! `ExitPlanMode` (the approval signal). Both get their own renderer here; there is no separate
//! plan event to render, which is declared as non-coverage rather than invented.

use crate::ToolOutcome;
use serde_json::Value;
use std::time::Duration;

/// The tool-call lead (`»`) — a console-log line at column 0, distinct from the transcript's
/// prompt and answer gutters (#319).
///
/// **#319 replaced the borrowed `●` bullet here.** `● Name(args)` with its parenthesised argument
/// envelope is the other CLI's tool-card head; Jack's calls read as console-log lines in the same
/// voice as [`card_summary`]'s shaped heads (`$ <cmd>`, `» read <path>`). `●` is still Jack's
/// *speaker* marker on a reply row, which is why only the tool-call lead moved.
pub const TOOL_CALL: &str = "\u{00bb} ";
/// The tool-result lead-in (`↳`) — result rows hang beneath their call, in the call's own voice.
///
/// **#319 replaced the borrowed `⎿` lead-in here.** The width is deliberately unchanged (two-space
/// indent, glyph, two spaces) so the payload still starts at column 5 — the column
/// [`TOOL_RESULT_CONT`] indents to and [`visual_rows`] folds at. [`strip_row_prefix`] strips
/// either prefix back off. `↳` is deliberately NOT a box-drawing glyph: `└`/`╰` are what
/// `Block::bordered` paints, and a content lead that shares a glyph with dialog chrome reads as a
/// border in the squint test #319 judges by.
pub const TOOL_RESULT: &str = "  \u{21b3}  ";
/// Continuation indent for a multi-line result — sits under the `↳` lead, flush at column 5.
pub const TOOL_RESULT_CONT: &str = "     ";

/// Maximum result lines drawn before a `… +N lines` remainder names the rest (#199). The same cap
/// every kind shares; a kind may add one summary row of its own on top.
const CAP: usize = 12;

/// The column budget one tool row keeps before it is folded (#295/U6). A result row is the densest
/// transcript material — a one-line JSON blob used to wrap into a flush-left stripe under its call,
/// reading as more answer. This is a *content* budget like [`CAP`], not a width measure: every
/// folded row is a real transcript line, so the pane's ratatui-measured heights stay authoritative
/// at any terminal width (a hand-rolled width wrap would have to mirror ratatui's word-wrap).
/// Public because the answer row folds at the same budget (#295/U8): a reply and a tool result
/// must break at the same column, or the transcript stops reading as one grid.
pub const ROW_WRAP: usize = 96;

/// How many columns of one logical row survive before the rest is named (#295/U6). A single-line
/// JSON result is truncated, not allowed to swallow the pane.
const ROW_SHOW: usize = ROW_WRAP * 2;

/// The tool families the transcript renders distinctly (T-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// Shell command execution.
    Bash,
    /// File read (its line-number gutter is stripped for this kind only).
    Read,
    /// In-place file edit (rendered as a diff when the tool supplies a patch).
    Edit,
    /// Whole-file write (rendered as a diff or a create/update summary).
    Write,
    /// Content search (a match summary plus the matched lines).
    Grep,
    /// Path glob (a file count plus the matched paths).
    Glob,
    /// The model's structured task list — the transcript's **plan** row.
    TodoWrite,
    /// HTTP fetch (a status line plus a body preview).
    WebFetch,
    /// Web search (a query plus results).
    WebSearch,
    /// A sub-agent dispatch (its report preview).
    Task,
    /// The plan-entry signal (the session goes read-only).
    EnterPlanMode,
    /// The plan-exit approval signal.
    ExitPlanMode,
    /// The model's structured question to the human (#792).
    AskUserQuestion,
    /// Any tool without a dedicated renderer — the generic capped block.
    Unknown,
}

impl ToolKind {
    /// Classify a tool by the name the renderer recorded from `ToolCallRequested`.
    ///
    /// An unknown or absent name is [`ToolKind::Unknown`], which keeps the pre-T-23 generic
    /// rendering: a tool Jack has not classified is never rendered as if it were another kind.
    #[must_use]
    pub fn from_name(name: Option<&str>) -> Self {
        match name {
            Some("Bash") => Self::Bash,
            Some("Read") => Self::Read,
            Some("Edit") => Self::Edit,
            Some("Write") => Self::Write,
            Some("Grep") => Self::Grep,
            Some("Glob") => Self::Glob,
            Some("TodoWrite") => Self::TodoWrite,
            Some("WebFetch") => Self::WebFetch,
            Some("WebSearch") => Self::WebSearch,
            Some("Task") => Self::Task,
            Some("EnterPlanMode") => Self::EnterPlanMode,
            Some("ExitPlanMode") => Self::ExitPlanMode,
            Some("AskUserQuestion") => Self::AskUserQuestion,
            _ => Self::Unknown,
        }
    }

    /// The tool's name — the label a header falls back to when the call was made with an empty name.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Bash => "Bash",
            Self::Read => "Read",
            Self::Edit => "Edit",
            Self::Write => "Write",
            Self::Grep => "Grep",
            Self::Glob => "Glob",
            Self::TodoWrite => "TodoWrite",
            Self::WebFetch => "WebFetch",
            Self::WebSearch => "WebSearch",
            Self::Task => "Task",
            Self::EnterPlanMode => "EnterPlanMode",
            Self::ExitPlanMode => "ExitPlanMode",
            Self::AskUserQuestion => "AskUserQuestion",
            Self::Unknown => "",
        }
    }
}

/// The visual weight of one rendered row. The renderer owns the actual palette (T-23 is about
/// *which* rows a kind produces, not which RGB a theme assigns them).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Ordinary output.
    Plain,
    /// Context, numbering, and the `… +N lines` remainder.
    Dim,
    /// A completed/favourable state (a created file, a completed todo item).
    Success,
    /// A caution (a denied call, a pending state worth noticing).
    Warning,
    /// A failure (a tool error, a removed diff line).
    Error,
    /// A kind's own summary line (a match count, an in-progress todo item).
    Accent,
}

/// One transcript row produced by the dispatcher: already fully prefixed (with lead-in/continuation
/// indentation) so both renderers draw the same shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolRow {
    /// The row's text, including its `↳` lead-in or continuation indent.
    pub text: String,
    /// The weight the renderer should draw it with.
    pub tone: Tone,
}

impl ToolRow {
    fn new(text: impl Into<String>, tone: Tone) -> Self {
        Self {
            text: text.into(),
            tone,
        }
    }

    /// A first detail row (or a summary row) under the call header.
    fn detail(text: impl Into<String>, tone: Tone) -> Self {
        let text = text.into();
        Self::new(format!("{TOOL_RESULT}{text}"), tone)
    }

    /// A continuation row beneath a detail row.
    fn cont(text: impl Into<String>, tone: Tone) -> Self {
        let text = text.into();
        Self::new(format!("{TOOL_RESULT_CONT}{text}"), tone)
    }
}

/// Shape one dispatcher row into the physical rows the transcript draws (#295/U6).
///
/// The first row keeps the dispatcher's own prefix (`↳` detail or continuation indent), and every
/// fold is indented by [`TOOL_RESULT_CONT`] so a wrapped result reads as *under the call*, never
/// flush at column 0 where it reads as another answer line. A row longer than the show budget is
/// truncated with a `… +N chars` tail rather than wrapping into a stripe.
#[must_use]
pub fn visual_rows(text: &str) -> Vec<String> {
    fold_rows(text, TOOL_RESULT_CONT, Some(ROW_SHOW))
}

/// Shape one logical **reasoning** row into the physical rows the transcript draws (#295/U1).
///
/// Two things deliberately differ from [`visual_rows`]. It never truncates: an expanded thought
/// block exists to show the reasoning whole, so a long line folds rather than being cut with a
/// `… +N chars` tail. And the caller supplies the continuation indent (`cont`), because reasoning
/// hangs under its own `⋯` lead-in, not under a tool result's `↳` — the row must read as the same
/// block, which is the whole defect: under `Wrap { trim: false }` an unfolded row restarts at
/// column 0 and reads as another answer line.
#[must_use]
pub fn thought_rows(text: &str, cont: &str) -> Vec<String> {
    fold_rows(text, cont, None)
}

/// Fold one logical row at [`ROW_WRAP`], indenting every continuation by `cont`.
///
/// `show` caps how many columns survive before the rest is dropped, and the last row names what
/// was cut (`… +N chars`); `None` keeps the row whole.
fn fold_rows(text: &str, cont: &str, show: Option<usize>) -> Vec<String> {
    let total = text.chars().count();
    let shown = show.map_or(total, |cap| total.min(cap));
    let mut rows: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut len = 0usize;
    for ch in text.chars().take(shown) {
        if len == ROW_WRAP {
            rows.push(current.trim_end().to_string());
            current = String::new();
            len = 0;
        }
        // Never open a folded row on the space the fold landed on; the first row keeps its own
        // prefix, which begins with spaces on purpose.
        if len == 0 && !rows.is_empty() && ch == ' ' {
            continue;
        }
        current.push(ch);
        len += 1;
    }
    if !current.is_empty() || rows.is_empty() {
        rows.push(current.trim_end().to_string());
    }
    for row in rows.iter_mut().skip(1) {
        row.insert_str(0, cont);
    }
    let dropped = total - shown;
    if dropped > 0 {
        if let Some(last) = rows.last_mut() {
            last.push_str(&format!(" \u{2026} +{dropped} chars"));
        }
    }
    rows
}

/// The console-log head for a tool call (`» Name args`).
///
/// The salient argument (and, for `TodoWrite`, the list length) comes from [`call_args`]; a
/// multi-line argument is folded onto one line because the header is a single transcript row.
#[must_use]
pub fn call_header(name: &str, input: &Value) -> String {
    let args = call_args(name, input);
    // #319: a console-log line, not the other CLI's `Name(args)` envelope. The name still leads so
    // an unclassified tool is never mislabelled as one of the shaped kinds (the T-23 rule).
    if args.is_empty() {
        format!("{TOOL_CALL}{name}")
    } else {
        format!("{TOOL_CALL}{name} {args}")
    }
}

/// The parenthesised argument shown in a call header, shaped per tool kind.
///
/// A known tool shows its *salient* argument (`Bash`→`command`, `Read`/`Edit`/`Write`→`file_path`,
/// `Grep`→`pattern in <path>`, `TodoWrite`→`N tasks`), never the raw JSON envelope. An unknown tool
/// falls back to a single string argument, then to compact JSON.
#[must_use]
pub fn call_args(name: &str, input: &Value) -> String {
    let kind = ToolKind::from_name(Some(name));
    match kind {
        ToolKind::Bash => collapse(get_str(input, "command")),
        ToolKind::Read | ToolKind::Edit | ToolKind::Write => get_str(input, "file_path"),
        ToolKind::Grep => {
            let pattern = get_str(input, "pattern");
            let scope = {
                let path = get_str(input, "path");
                if path.is_empty() {
                    get_str(input, "glob")
                } else {
                    path
                }
            };
            if scope.is_empty() {
                pattern
            } else {
                format!("{pattern} in {scope}")
            }
        }
        ToolKind::Glob => get_str(input, "pattern"),
        ToolKind::TodoWrite => {
            let n = input
                .get("todos")
                .and_then(Value::as_array)
                .map_or(0, Vec::len);
            match n {
                1 => "1 task".to_string(),
                n => format!("{n} tasks"),
            }
        }
        ToolKind::WebFetch => get_str(input, "url"),
        ToolKind::WebSearch => get_str(input, "query"),
        ToolKind::Task => get_str(input, "description"),
        ToolKind::EnterPlanMode => "read-only".to_string(),
        ToolKind::ExitPlanMode => "plan ready".to_string(),
        // #792: the questions themselves are drawn in the dialog below the composer, so the call's
        // argument slot stays short rather than echoing the whole `questions` array.
        ToolKind::AskUserQuestion => "asking you".to_string(),
        ToolKind::Unknown => generic_args(input),
    }
}

/// Render a finished call as kind-specific result rows.
///
/// Never returns an empty vector: an `Ok` with no output still draws one row. `tool` is the name
/// recorded at `ToolCallRequested`; `None` (the name was not recorded) takes the generic shape.
///
/// The structured `data` payload is used when present, but it is **not** assumed: the live
/// `ToolCallFinished` carries the wire result string (structured digests travel separately for the
/// model/transcript), so every kind also parses its own `content` shape. The string `Found N files`
/// of a `Grep`, the `[x]` checklist of a `TodoWrite`, and `File created successfully at: …` of a
/// `Write` are all dispatched without `data`.
#[must_use]
pub fn result_rows(tool: Option<&str>, outcome: &ToolOutcome) -> Vec<ToolRow> {
    match outcome {
        ToolOutcome::Ok { content, data } => {
            ok_rows(ToolKind::from_name(tool), content, data.as_ref())
        }
        ToolOutcome::Error { message } => {
            vec![ToolRow::detail(format!("error: {message}"), Tone::Error)]
        }
        ToolOutcome::Denied { reason, .. } => {
            vec![ToolRow::detail(format!("denied: {reason}"), Tone::Warning)]
        }
    }
}

/// A **one-line** summary for the headless text sink (`jack -p`), shaped per kind.
///
/// The interactive transcript draws [`result_rows`]; the plain-text sink must not grow a
/// multi-line block, so it picks the kind's decisive line. Kinds whose full output is the result
/// (`Bash`, `Task`, unknown tools) keep their content verbatim — the previous behavior — so a `-p`
/// transcript never loses output.
#[must_use]
pub fn headless_summary(tool: Option<&str>, outcome: &ToolOutcome) -> String {
    match outcome {
        ToolOutcome::Error { message } => format!("error: {message}"),
        ToolOutcome::Denied { reason, .. } => format!("denied: {reason}"),
        ToolOutcome::Ok { content, data } => match ToolKind::from_name(tool) {
            ToolKind::Grep
            | ToolKind::Glob
            | ToolKind::Read
            | ToolKind::Edit
            | ToolKind::Write
            | ToolKind::TodoWrite
            | ToolKind::WebFetch
            | ToolKind::EnterPlanMode
            | ToolKind::ExitPlanMode => result_rows(tool, outcome)
                .into_iter()
                .map(|row| strip_row_prefix(&row.text).to_string())
                .collect::<Vec<_>>()
                .join(" \u{b7} "),
            ToolKind::Bash | ToolKind::WebSearch | ToolKind::Task | ToolKind::Unknown => {
                if content.is_empty() && data.is_none() {
                    "(no output)".to_string()
                } else {
                    content.clone()
                }
            }
            // #792: the tool result is the human's answer; it is content, not a body to shape.
            ToolKind::AskUserQuestion => {
                if content.is_empty() && data.is_none() {
                    "(no answer)".to_string()
                } else {
                    content.clone()
                }
            }
        },
    }
}

fn ok_rows(kind: ToolKind, content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    match kind {
        ToolKind::Bash => raw_block(content, false),
        ToolKind::Read => read_rows(content, data),
        ToolKind::Edit | ToolKind::Write => edit_rows(kind, content, data),
        ToolKind::Grep => grep_rows(content, data),
        ToolKind::Glob => glob_rows(content, data),
        ToolKind::TodoWrite => todo_rows(content, data),
        ToolKind::WebFetch => webfetch_rows(content, data),
        ToolKind::EnterPlanMode => enter_plan_rows(content, data),
        ToolKind::ExitPlanMode => exit_plan_rows(content, data),
        // #792: the answer is a sentence, not a structured body — the generic block is right.
        ToolKind::Task | ToolKind::WebSearch | ToolKind::Unknown | ToolKind::AskUserQuestion => {
            raw_block(content, false)
        }
    }
}

/// The generic capped block (#199): a preview plus a named remainder.
fn raw_block(content: &str, strip_gutter: bool) -> Vec<ToolRow> {
    let lines: Vec<&str> = content.lines().collect();
    if lines.is_empty() {
        return vec![ToolRow::detail("(no output)", Tone::Dim)];
    }
    let shown = lines.len().min(CAP);
    let clean = |line: &str| -> String {
        if strip_gutter {
            strip_read_gutter(line).to_string()
        } else {
            line.to_string()
        }
    };
    let mut rows = vec![ToolRow::detail(clean(lines[0]), Tone::Plain)];
    for line in lines.iter().skip(1).take(shown.saturating_sub(1)) {
        rows.push(ToolRow::cont(clean(line), Tone::Plain));
    }
    let remainder = lines.len().saturating_sub(shown);
    if remainder > 0 {
        rows.push(ToolRow::detail(
            format!("\u{2026} +{remainder} lines"),
            Tone::Dim,
        ));
    }
    rows
}

/// `Read`: the content with its `  <n>\t` gutter stripped (#199 — Read-only), plus the windowed
/// range when the tool reports it (`read 5 of 40 lines`), which is the kind-specific summary.
fn read_rows(content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let mut rows = raw_block(content, true);
    if let Some(file) = data.and_then(|d| d.get("file")) {
        let num = file.get("numLines").and_then(Value::as_u64);
        let total = file.get("totalLines").and_then(Value::as_u64);
        if let (Some(num), Some(total)) = (num, total) {
            if total > num {
                rows.push(ToolRow::detail(
                    format!("read {num} of {total} lines"),
                    Tone::Dim,
                ));
            }
        }
    }
    rows
}

/// `Edit`/`Write`: a `@@ -N @@` hunk with `+`/`-`/context lines when the tool supplies a
/// `structuredPatch` (#74), else the kind's one-line create/update summary.
fn edit_rows(kind: ToolKind, content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let mut rows = Vec::new();
    let data_path = data
        .and_then(|d| d.get("filePath"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let data_created = data
        .and_then(|d| d.get("type"))
        .and_then(Value::as_str)
        .is_some_and(|t| t == "create");
    let mut any_hunk = false;
    if let Some(hunks) = data
        .and_then(|d| d.get("structuredPatch"))
        .and_then(Value::as_array)
    {
        for hunk in hunks {
            let Some(lines) = hunk.get("lines").and_then(Value::as_array) else {
                continue;
            };
            if let Some(old) = hunk.get("oldStart").and_then(Value::as_i64) {
                rows.push(ToolRow::new(format!("@@ -{old} @@"), Tone::Dim));
            }
            for line in lines {
                if let Some(text) = line.as_str() {
                    let tone = match text.chars().next() {
                        Some('+') => Tone::Success,
                        Some('-') => Tone::Error,
                        Some('\\') => Tone::Dim,
                        _ => Tone::Plain,
                    };
                    rows.push(ToolRow::new(text.to_string(), tone));
                    any_hunk = true;
                }
            }
        }
    }
    // The live path carries only the result string, so the summary is also parsed from it.
    let (created, path) = if data_path.is_empty() {
        match edit_summary_from_content(content) {
            Some((created, path)) => (created, path),
            None => (data_created, String::new()),
        }
    } else {
        (data_created, data_path.to_string())
    };
    if path.is_empty() {
        if !any_hunk && !content.is_empty() {
            rows.push(ToolRow::detail(content.to_string(), Tone::Plain));
        }
        if rows.is_empty() {
            rows.push(ToolRow::detail("(no output)", Tone::Dim));
        }
        return rows;
    }
    let verb = match (kind, created) {
        (ToolKind::Write, true) => "created",
        (ToolKind::Write, false) => "updated",
        _ => "edited",
    };
    rows.push(ToolRow::detail(format!("{verb} {path}"), Tone::Success));
    rows
}

/// Parse an `Edit`/`Write` result string for its path and whether the file was created. The tool's
/// own wording is the contract (`crates/jack-tools/src/write.rs` / `edit.rs`).
fn edit_summary_from_content(content: &str) -> Option<(bool, String)> {
    let first = content.lines().next()?.trim();
    if let Some(path) = first.strip_prefix("File created successfully at: ") {
        return Some((true, path.trim().to_string()));
    }
    let rest = first.strip_prefix("The file ")?;
    let path = rest.strip_suffix(" has been updated successfully.")?;
    Some((false, path.trim().to_string()))
}

/// `Grep`: a match summary, then the matched lines (or filenames).
///
/// The structured payload gives the counts directly; the live result string carries the same facts
/// in its own shapes (`Found N files\n…`, `…\n\nFound N total occurrences across M files.`, or
/// plain `path:line:text` hits), which are parsed when `data` is absent.
fn grep_rows(content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let Some(d) = data else {
        return grep_rows_from_content(content);
    };
    let mode = d.get("mode").and_then(Value::as_str).unwrap_or("");
    let num_files = d.get("numFiles").and_then(Value::as_u64).unwrap_or(0);
    let num_lines = d.get("numLines").and_then(Value::as_u64).unwrap_or(0);
    let num_matches = d.get("numMatches").and_then(Value::as_u64).unwrap_or(0);
    let summary = match mode {
        "count" => format!("{num_matches} matches across {num_files} files"),
        "files_with_matches" => format!("{num_files} files matched"),
        // The content mode's structured payload reports `numFiles: 0` (the tool counts lines, not
        // files), so the summary names lines alone rather than printing "in 0 files".
        "content" => format!("{num_lines} matching lines"),
        _ => format!("{num_files} files matched"),
    };
    let mut rows = vec![ToolRow::detail(summary, Tone::Accent)];
    if mode == "files_with_matches" {
        if let Some(names) = d.get("filenames").and_then(Value::as_array) {
            push_capped(&mut rows, names.iter().filter_map(Value::as_str), Tone::Dim);
            return rows;
        }
    }
    // Content/count modes carry the matches in `content`; the leading `Found …` line is already
    // named by the summary, so it is not repeated.
    let body: Vec<&str> = content
        .lines()
        .filter(|line| !line.trim_start().starts_with("Found "))
        .filter(|line| !line.trim().is_empty())
        .collect();
    push_capped(&mut rows, body.into_iter(), Tone::Dim);
    rows
}

/// The `Grep` result string without a structured payload (the live path).
fn grep_rows_from_content(content: &str) -> Vec<ToolRow> {
    let trimmed = content.trim();
    if trimmed.is_empty() || trimmed == "No files found" {
        return vec![ToolRow::detail("no matches", Tone::Dim)];
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    // Files mode: `Found N files` then one path per line.
    if lines[0].starts_with("Found ") && lines[0].ends_with(" files") {
        let mut rows = vec![ToolRow::detail(lines[0], Tone::Accent)];
        push_capped(&mut rows, lines.iter().skip(1).copied(), Tone::Dim);
        return rows;
    }
    // Count mode: hits, then the trailing `Found N total occurrences across M files.` summary.
    if let Some(last) = lines.last() {
        if last.starts_with("Found ") && last.contains("total occurrences") {
            let mut rows = vec![ToolRow::detail(*last, Tone::Accent)];
            push_capped(
                &mut rows,
                lines[..lines.len() - 1]
                    .iter()
                    .copied()
                    .filter(|l| !l.trim().is_empty()),
                Tone::Dim,
            );
            return rows;
        }
    }
    // Content mode: bare `path:line:text` hits; the count is the summary.
    let hits = lines.len();
    let mut rows = vec![ToolRow::detail(
        match hits {
            1 => "1 matching line".to_string(),
            n => format!("{n} matching lines"),
        },
        Tone::Accent,
    )];
    push_capped(
        &mut rows,
        lines.into_iter().filter(|l| !l.trim().is_empty()),
        Tone::Dim,
    );
    rows
}

/// `Glob`: a file count and the matched paths.
///
/// Without a structured payload the live string is one path per line (`No files found` on a miss),
/// so the count and the paths are derived from it.
fn glob_rows(content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let Some(d) = data else {
        let trimmed = content.trim();
        if trimmed.is_empty() || trimmed == "No files found" {
            return vec![ToolRow::detail("no files found", Tone::Dim)];
        }
        let names: Vec<&str> = trimmed.lines().filter(|l| !l.trim().is_empty()).collect();
        let mut rows = vec![ToolRow::detail(
            match names.len() {
                1 => "1 file found".to_string(),
                n => format!("{n} files found"),
            },
            Tone::Accent,
        )];
        push_capped(&mut rows, names.into_iter(), Tone::Dim);
        return rows;
    };
    let num_files = d.get("numFiles").and_then(Value::as_u64).unwrap_or(0);
    let mut rows = vec![ToolRow::detail(
        match num_files {
            1 => "1 file found".to_string(),
            n => format!("{n} files found"),
        },
        Tone::Accent,
    )];
    if let Some(names) = d.get("filenames").and_then(Value::as_array) {
        push_capped(&mut rows, names.iter().filter_map(Value::as_str), Tone::Dim);
    }
    if d.get("truncated").and_then(Value::as_bool) == Some(true) {
        rows.push(ToolRow::detail("results truncated", Tone::Warning));
    }
    rows
}

/// `TodoWrite` — the transcript's **plan** row: a checklist with `[x]`/`[~]`/`[ ]` markers, never
/// the JSON envelope. Status decides the weight (completed green, in-progress accented, pending dim).
fn todo_rows(content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let items = data.and_then(|d| d.get("todos")).and_then(Value::as_array);
    if let Some(items) = items {
        let mut rows = Vec::new();
        let rendered: Vec<ToolRow> = items
            .iter()
            .filter_map(|item| {
                let text = item.get("content").and_then(Value::as_str)?;
                let status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .unwrap_or("pending");
                let (mark, tone) = match status {
                    "completed" => ("[x]", Tone::Success),
                    "in_progress" => ("[~]", Tone::Accent),
                    _ => ("[ ]", Tone::Dim),
                };
                Some(ToolRow::detail(format!("{mark} {text}"), tone))
            })
            .collect();
        rows.extend(rendered.into_iter().take(CAP));
        if items.len() > CAP {
            rows.push(ToolRow::detail(
                format!("\u{2026} +{} tasks", items.len() - CAP),
                Tone::Dim,
            ));
        }
        if rows.is_empty() {
            rows.push(ToolRow::detail("no tasks", Tone::Dim));
        }
        return rows;
    }
    // The live result carries the tool's own checklist text (`[x]`/`[~]`/`[ ]`), so the same
    // markers drive the rows, and their weight comes from the marker.
    let mut rows: Vec<ToolRow> = content
        .lines()
        .filter(|line| !line.trim().is_empty())
        .take(CAP)
        .map(|line| {
            let tone = if line.starts_with("[x]") {
                Tone::Success
            } else if line.starts_with("[~]") {
                Tone::Accent
            } else {
                Tone::Dim
            };
            ToolRow::detail(line.to_string(), tone)
        })
        .collect();
    if rows.is_empty() {
        rows.push(ToolRow::detail("(no tasks)", Tone::Dim));
    }
    rows
}

/// `WebFetch`: a status line plus a body preview (the body is the tool's result, #162).
fn webfetch_rows(content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let Some(d) = data else {
        return raw_block(content, false);
    };
    let code = d.get("code").and_then(Value::as_u64).unwrap_or(0);
    let code_text = d.get("codeText").and_then(Value::as_str).unwrap_or("");
    let bytes = d.get("bytes").and_then(Value::as_u64).unwrap_or(0);
    let status = format!("HTTP {code} {code_text} \u{b7} {bytes} bytes");
    let mut rows = vec![ToolRow::detail(status.trim_end(), Tone::Accent)];
    push_capped(
        &mut rows,
        content
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(CAP),
        Tone::Dim,
    );
    rows
}

/// `EnterPlanMode` (#431): the entry signal — the session is read-only from here until a plan is
/// approved.
fn enter_plan_rows(content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let Some(d) = data else {
        return vec![ToolRow::detail(content, Tone::Success)];
    };
    let mut rows = vec![ToolRow::detail(
        "plan mode \u{b7} read-only until a plan is approved",
        Tone::Success,
    )];
    check_enter_plan_marker(d, &mut rows);
    rows
}

/// The one structured fact an approved entry reports. Kept as a helper so the renderer and its
/// tests read the payload the same way (the tool answers `{ "enterPlanMode": true }`).
fn check_enter_plan_marker(data: &Value, rows: &mut Vec<ToolRow>) {
    if data.get("enterPlanMode").and_then(Value::as_bool) == Some(true) {
        rows.push(ToolRow::cont(
            "edits and mutating commands are refused until the plan is approved",
            Tone::Dim,
        ));
    }
}

/// `ExitPlanMode`: the approval signal, plus the number of prompts it pre-cleared.
fn exit_plan_rows(content: &str, data: Option<&Value>) -> Vec<ToolRow> {
    let Some(d) = data else {
        return vec![ToolRow::detail(content, Tone::Success)];
    };
    let mut rows = vec![ToolRow::detail(
        "plan approved \u{b7} edits unlocked",
        Tone::Success,
    )];
    if let Some(prompts) = d.get("allowedPrompts").and_then(Value::as_array) {
        if !prompts.is_empty() {
            rows.push(ToolRow::cont(
                format!("{} approved prompt(s)", prompts.len()),
                Tone::Dim,
            ));
        }
    }
    rows
}

fn push_capped<'a, I: Iterator<Item = &'a str>>(rows: &mut Vec<ToolRow>, items: I, tone: Tone) {
    let all: Vec<&str> = items.collect();
    let shown = all.len().min(CAP);
    for item in all.iter().take(shown) {
        rows.push(ToolRow::cont(*item, tone));
    }
    if all.len() > shown {
        rows.push(ToolRow::detail(
            format!("\u{2026} +{} lines", all.len() - shown),
            Tone::Dim,
        ));
    }
}

/// Strip the dispatcher's own row prefix, for the one-line headless sink.
fn strip_row_prefix(text: &str) -> &str {
    text.strip_prefix(TOOL_RESULT)
        .or_else(|| text.strip_prefix(TOOL_RESULT_CONT))
        .unwrap_or(text)
}

fn get_str(input: &Value, key: &str) -> String {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_default()
}

/// One tool call as quiet mode's single row: state marker, tool name, primary target, nothing else.
#[cfg(feature = "tui")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuietCall {
    /// The state marker: `\u{2714}` ok, `\u{2718}` failed, `\u{2298}` denied, `\u{25cc}` interrupted.
    pub mark: char,
    /// The marker's tone.
    pub tone: Tone,
    /// The tool's name.
    pub name: String,
    /// The file, command, query or URL it acted on, on one line and uncut.
    pub target: String,
}

#[cfg(feature = "tui")]
impl QuietCall {
    /// Describe a call that has not finished; [`Self::finished`] sets how it ended.
    #[must_use]
    pub fn new(name: &str, input: &Value) -> Self {
        Self {
            mark: '\u{25cc}',
            tone: Tone::Warning,
            name: name.to_string(),
            target: collapse(quiet_target(name, input)),
        }
    }

    /// The same call with the marker its outcome earns.
    #[must_use]
    pub fn finished(mut self, outcome: &ToolOutcome) -> Self {
        (self.mark, self.tone) = match outcome {
            ToolOutcome::Ok { .. } => ('\u{2714}', Tone::Success),
            ToolOutcome::Error { .. } => ('\u{2718}', Tone::Error),
            ToolOutcome::Denied { .. } => ('\u{2298}', Tone::Warning),
        };
        self
    }

    /// The name and target cut so that `name target` takes at most `room` columns.
    ///
    /// A path loses its head, because the file name is the part that identifies it; anything else
    /// loses its tail.
    #[must_use]
    pub fn fit(&self, room: usize) -> (String, String) {
        let name = elide_tail(&self.name, room);
        let left = room.saturating_sub(crate::tui::text_width(&name) + 1);
        // One column holds only the ellipsis, which says nothing.
        if left < 2 {
            return (name, String::new());
        }
        let is_path =
            self.target.contains('/') && !self.target.contains(' ') && !self.target.contains("://");
        let target = if is_path {
            elide_head(&self.target, left)
        } else {
            elide_tail(&self.target, left)
        };
        (name, target)
    }
}

/// The argument a quiet row names. An unclassified tool (MCP, `Skill`, \u{2026}) has no known salient
/// argument, so the usual target-like keys are tried before the first string; never raw JSON.
#[cfg(feature = "tui")]
fn quiet_target(name: &str, input: &Value) -> String {
    if ToolKind::from_name(Some(name)) != ToolKind::Unknown {
        return call_args(name, input);
    }
    const TARGET_KEYS: &[&str] = &[
        "file_path",
        "notebook_path",
        "path",
        "command",
        "query",
        "url",
        "uri",
        "pattern",
        "skill",
        "name",
        "id",
        "description",
    ];
    let text = |v: &Value| {
        v.as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
    };
    match input {
        Value::Object(map) => TARGET_KEYS
            .iter()
            .find_map(|key| map.get(*key).and_then(text))
            .or_else(|| map.values().find_map(text))
            .or_else(|| {
                map.values()
                    .find(|v| v.is_number() || v.is_boolean())
                    .map(Value::to_string)
            })
            .unwrap_or_default(),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

/// Every argument of a call, in full, as `key: value` lines. Empty for a call with no arguments.
#[cfg(feature = "tui")]
#[must_use]
pub fn arg_lines(input: &Value) -> Vec<String> {
    let show = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match input {
        Value::Object(map) => map
            .iter()
            .flat_map(|(key, value)| {
                format!("{key}: {}", show(value))
                    .lines()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .collect(),
        Value::Null => Vec::new(),
        other => show(other).lines().map(str::to_string).collect(),
    }
}

/// Cut `text` to `room` display columns, marking a cut with a trailing `\u{2026}`.
#[cfg(feature = "tui")]
#[must_use]
pub fn elide_tail(text: &str, room: usize) -> String {
    if crate::tui::text_width(text) <= room {
        return text.to_string();
    }
    if room == 0 {
        return String::new();
    }
    let mut out = String::new();
    for c in text.chars() {
        out.push(c);
        if crate::tui::text_width(&out) > room - 1 {
            out.pop();
            break;
        }
    }
    format!("{}\u{2026}", out.trim_end())
}

/// Cut `text` to `room` display columns from the front, marking the cut with a leading `\u{2026}`.
#[cfg(feature = "tui")]
fn elide_head(text: &str, room: usize) -> String {
    if crate::tui::text_width(text) <= room {
        return text.to_string();
    }
    if room == 0 {
        return String::new();
    }
    let mut from = text.len();
    for (i, _) in text.char_indices().rev() {
        if crate::tui::text_width(&text[i..]) > room - 1 {
            break;
        }
        from = i;
    }
    format!("\u{2026}{}", &text[from..])
}

/// The first sentence of some prose, without its markdown: the one-line form of a thought or of
/// narration. Empty when the text holds no words outside a code fence.
#[cfg(feature = "tui")]
#[must_use]
pub fn first_sentence(text: &str) -> String {
    let mut fenced = false;
    let line = text.lines().map(str::trim).find(|line| {
        if line.starts_with("```") {
            fenced = !fenced;
            return false;
        }
        !fenced && line.chars().any(char::is_alphanumeric)
    });
    let Some(line) = line else {
        return String::new();
    };
    let line = line
        .trim_start_matches(['#', '>', '-', '*', '+', ' '])
        .replace("**", "")
        .replace('`', "");
    let line = collapse(line);
    // A sentence ends at `. `, `! ` or `? `. A very short head is an abbreviation (`e.g. `) or an
    // interjection (`OK. `), so it does not end one.
    let end = line
        .match_indices(['.', '!', '?'])
        .find(|(i, _)| *i >= 12 && line[i + 1..].starts_with(' '))
        .map(|(i, _)| i + 1);
    line[..end.unwrap_or(line.len())]
        .trim_end_matches(':')
        .to_string()
}

/// Fold a multi-line argument onto one transcript row (the header is one row).
fn collapse(s: String) -> String {
    let folded = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if folded.is_empty() && !s.is_empty() {
        s.trim().to_string()
    } else {
        folded
    }
}

/// How much of an unclassified tool's argument a header shows before it is elided (#358).
///
/// Narrower than [`ROW_SHOW`] on purpose: a `» Name args` head is ONE transcript row and is not
/// folded through [`visual_rows`], so an unbounded argument is what used to wrap the row over
/// three lines of terminal — the operator's complaint about `sage_task`.
const GENERIC_ARGS_SHOW: usize = 64;

/// The pre-T-23 argument rule for a tool without a kind: its most telling string value, then
/// compact JSON, then empty — never a multi-line blob and never a whole multi-key envelope (#358).
///
/// "Most telling" is the sole string value when there is one, otherwise the LONGEST one: a summary
/// field (`content`, `query`, `prompt`) reads longer than the id or the status beside it. Ties keep
/// the first in the map's own order, so the label is deterministic.
fn generic_args(input: &Value) -> String {
    let compact = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let picked = match input {
        Value::Object(map) => {
            let mut strings = map.values().filter_map(Value::as_str);
            strings.next().map(|first| {
                strings
                    .fold(first, |best, s| if s.len() > best.len() { s } else { best })
                    .to_string()
            })
        }
        Value::Null => return String::new(),
        other => Some(compact(other)),
    };
    match picked {
        Some(text) => elide(&collapse(text), GENERIC_ARGS_SHOW),
        None => elide(&collapse(compact(input)), GENERIC_ARGS_SHOW),
    }
}

/// Cut `s` to at most `max` characters, naming the rest with `…` (#358).
///
/// Character-wise, so a multi-byte argument is never split mid-scalar; the elision is one cell, so
/// the header stays the single row it promises to be.
fn elide(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('\u{2026}');
    out
}

/// The live tool card's one-line call header (#319).
///
/// The card is the tool's own visual layer, so its header reads as a console-log line rather than
/// the other CLI's `● Name(args)` envelope: `$ cargo test`, `» read src/lib.rs:120-180`,
/// `» edit <path>`.
/// Kinds without a shell-like spelling keep the generic header, so an unclassified tool is never
/// mislabelled as one of the shaped ones (the T-23 rule).
#[must_use]
pub fn card_summary(name: &str, input: &Value) -> String {
    match ToolKind::from_name(Some(name)) {
        ToolKind::Bash => {
            let cmd = input.get("command").and_then(Value::as_str).unwrap_or("");
            format!("$ {cmd}")
        }
        ToolKind::Read => {
            let path = input.get("file_path").and_then(Value::as_str).unwrap_or("");
            let offset = input.get("offset").and_then(Value::as_u64);
            let limit = input.get("limit").and_then(Value::as_u64);
            match (offset, limit) {
                (Some(o), Some(l)) => format!("\u{00bb} read {path}:{o}-{}", o + l),
                (Some(o), None) => format!("\u{00bb} read {path}:{o}"),
                _ => format!("\u{00bb} read {path}"),
            }
        }
        ToolKind::Grep => {
            let pat = input.get("pattern").and_then(Value::as_str).unwrap_or("");
            format!("\u{00bb} grep {pat}")
        }
        ToolKind::Glob => {
            let pat = input.get("pattern").and_then(Value::as_str).unwrap_or("");
            format!("\u{00bb} glob {pat}")
        }
        ToolKind::Edit => {
            let path = input.get("file_path").and_then(Value::as_str).unwrap_or("");
            format!("{TOOL_CALL}edit {path}")
        }
        // #792: the question is already on screen in its own dialog below the composer, so the card
        // must not echo the raw `{"questions":[{"header":…` JSON underneath it. A pointer beats a
        // restatement — and the same short summary is what the finished card keeps afterwards.
        ToolKind::AskUserQuestion => "asking you \u{2193}".to_string(),
        _ => call_header(name, input),
    }
}

/// The collapsed **header** line a finished card leaves in the transcript (#319, #336).
///
/// The pair is `(text, tone)`: success is green, a denial is a warning, and **only a real failure
/// is red**. The header carries the call summary, the verdict/duration, the `result` phrase and the
/// output's line count — the `· N lines` tail the #319 contract pins (the `tui-parity` U6 capture
/// asserts it on the call row). The phrase is **additive** (#358): it rides between the verdict and
/// that tail, so a header with no phrase is byte-for-byte the #319 shape. The collapsed block is
/// this header **alone**: #358 retired the per-row hint that #336 used to draw beneath it, and the
/// expand key is now advertised once in the footer ([`crate::keymap::Keymap::composer_hints`]), so
/// expansion adds the body only.
#[must_use]
pub fn card_header(
    summary: &str,
    outcome: &ToolOutcome,
    elapsed: Duration,
    lines: usize,
    result: Option<&str>,
) -> (String, Tone) {
    let head = summary;
    // #295 span form: a call that ran for minutes says `2m03s`, not `123.4s` — the same span the
    // status row beside it draws. Sub-minute spans keep the `0.1s` shape every pinned frame uses.
    let span = crate::status::fmt_span(elapsed.as_secs_f64(), 1);
    // #358: the result phrase rides between the verdict and the pinned `· N lines` volume, so the
    // one visible line says what the call *returned* as well as how much of it there was. Absent a
    // phrase the header is byte-for-byte the #319 shape.
    let mid = match result {
        Some(text) if !text.is_empty() => format!(" \u{b7} {text}"),
        _ => String::new(),
    };
    match outcome {
        ToolOutcome::Ok { .. } => (
            format!("{head}  \u{2714} ok {span}{mid} \u{b7} {lines} lines"),
            Tone::Success,
        ),
        ToolOutcome::Error { message } => {
            // #389: a failed Bash call now carries its captured output on the lines after the
            // exit-code line, so the header parses only that first line. A bare `Exit code N`
            // (a silent failure) yields the same `exit N` as before.
            let exit = message
                .lines()
                .next()
                .and_then(|line| line.strip_prefix("Exit code "))
                .and_then(|rest| rest.trim().parse::<i32>().ok());
            let tail = match exit {
                Some(code) => format!("\u{2718} exit {code}{mid} \u{b7} {lines} lines"),
                None => format!("\u{2718} error{mid} \u{b7} {lines} lines"),
            };
            (format!("{head}  {tail}"), Tone::Error)
        }
        ToolOutcome::Denied { .. } => (format!("{head}  \u{2298} denied"), Tone::Warning),
    }
}

/// The short **result** phrase a finished card's header carries (#358): what the call returned,
/// not how much of it there was.
///
/// The `· N lines` volume stays — it is the #319 contract the `tui-parity` U6 arm pins — so this
/// is deliberately **additive**. Kinds whose first result row *is* their decisiveness in one phrase
/// (`Grep`'s match count, `Glob`'s file count, `Edit`/`Write`'s `edited <path>`) contribute it; a
/// `Bash` contributes the counts of a recognised test-runner summary and **nothing else**. Raw
/// output never reaches the header: the collapsed card's contract (#319/#336) is that the body is
/// not drawn in the chat pane, so echoing even an elided line leaks it. A `Read` returns `None`:
/// its volume is its result, and inventing a phrase there would restate the line count in words.
#[must_use]
pub fn card_result_summary(tool: Option<&str>, outcome: &ToolOutcome) -> Option<String> {
    let ToolOutcome::Ok { content, data } = outcome else {
        return None;
    };
    let kind = ToolKind::from_name(tool);
    let phrase = match kind {
        ToolKind::Grep | ToolKind::Glob | ToolKind::Edit | ToolKind::Write => {
            let rows = ok_rows(kind, content, data.as_ref());
            let first = rows.first()?;
            strip_row_prefix(&first.text).to_string()
        }
        ToolKind::Bash => bash_test_summary(content)?,
        _ => return None,
    };
    let phrase = phrase.trim().to_string();
    (!phrase.is_empty()).then_some(phrase)
}

/// The one typed shape a `Bash` result is recognised by (#358): a test-runner summary line,
/// `test result: ok. 18 passed; 0 failed; …` → `18 passed`. Any other output contributes no
/// phrase — see [`card_result_summary`] for why raw text must never reach the header.
///
/// A red card needs no phrase at all: `ToolOutcome::Error` carries only `Exit code N`, and that
/// typed verdict is already the header's result.
fn bash_test_summary(content: &str) -> Option<String> {
    let line = content
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with("test result:"))?;
    let words: Vec<&str> = line.split_whitespace().collect();
    let count_before = |label: &str| -> Option<u32> {
        words
            .windows(2)
            .find(|pair| pair[1].trim_end_matches(';') == label)
            .and_then(|pair| pair[0].parse().ok())
    };
    match count_before("failed") {
        Some(failed) if failed > 0 => Some(format!("{failed} failed")),
        _ => count_before("passed").map(|passed| format!("{passed} passed")),
    }
}

/// The one-line hint under a collapsed tool block (#336): how many output lines are hidden and the
/// key that reveals them. `key` is the **live** binding's label, so a rebound key is never
/// mis-advertised (the T-50 rule).
///
/// #358 retired the per-row form of this hint — the expand key is advertised once in the footer
/// ([`crate::keymap::Keymap::composer_hints`]), so a column of collapsed rows no longer repeats it.
/// Nothing draws this row any more, and no production caller remains: the inline expansion's
/// remainder row names its count **without** a key, because the key is the footer's job. This
/// function survives so a caller that does want the keyed wording has it, and its unit test pins
/// the exact text; [`card_remainder`] is the row a failure block actually draws.
#[must_use]
pub fn card_hint(hidden: usize, key: &str) -> String {
    format!("\u{2026} +{hidden} lines ({key} to expand)")
}

/// The remainder row under a **failed** card's preview (#360): how many output lines sit *below*
/// the first [`card_error_preview`] lines that stay visible.
///
/// Deliberately not [`card_hint`]: that one names the whole output (`… +40 lines`), whereas a
/// failure already shows its first lines, so its remainder is what is left *under* them. The
/// distinction is what makes the number true — see #360 for the two-source mismatch this row
/// replaces. Nor does it repeat the expand key: #358 advertises that once, in the footer, and a
/// column of failed blocks must not bring back a per-row copy.
#[must_use]
pub fn card_remainder(hidden: usize) -> String {
    format!("\u{2026} +{hidden} lines below")
}

/// The verb a run summary counts a tool under (#358): `read`, `search`, `edit`, … — the operator's
/// own vocabulary, not the wire name. Unknown tools say `tool`, so nothing is mislabelled
/// (the same rule [`card_summary`] follows for an unclassified call).
#[must_use]
pub fn run_verb(name: &str) -> &'static str {
    match ToolKind::from_name(Some(name)) {
        ToolKind::Read => "read",
        ToolKind::Grep | ToolKind::Glob | ToolKind::WebSearch => "search",
        ToolKind::Edit => "edit",
        ToolKind::Write => "write",
        ToolKind::Bash => "command",
        ToolKind::TodoWrite | ToolKind::EnterPlanMode | ToolKind::ExitPlanMode => "plan",
        ToolKind::WebFetch => "fetch",
        ToolKind::Task => "agent",
        // #792: `2 questions` reads better in a run summary than `2 tools`.
        ToolKind::AskUserQuestion => "question",
        ToolKind::Unknown => "tool",
    }
}

/// Pluralise a run verb for a count (#358): `1 edit`, `6 reads`, `2 searches`.
fn run_plural(verb: &str, n: usize) -> String {
    if n == 1 {
        return format!("1 {verb}");
    }
    if verb.ends_with('s') || verb.ends_with("ch") {
        format!("{n} {verb}es")
    } else {
        format!("{n} {verb}s")
    }
}

/// One dim summary row for a **run** of consecutive tool calls (#358).
///
/// `members` is `(tool name, duration, failed)` per call, in call order. The row counts verbs in
/// first-seen order — `▸ 6 reads · 2 searches · 1 edit  ✔ ok 12.4s` — calls out failures
/// (`· 1 failed`) and takes the error tone when any did, so a failed call stays visible on the
/// collapsed summary, which is the operator's done-when (e).
#[must_use]
pub fn run_summary(members: &[(String, Duration, bool)]) -> (String, Tone) {
    let failed = members.iter().filter(|(_, _, failed)| *failed).count();
    let secs: f64 = members.iter().map(|(_, d, _)| d.as_secs_f64()).sum();
    // #295 span form: a run whose members add up to minutes sums to `2m03s`, not `123.4s`.
    let span = crate::status::fmt_span(secs, 1);
    let mut counts: Vec<(&'static str, usize)> = Vec::new();
    for (name, _, _) in members {
        let verb = run_verb(name);
        match counts.iter_mut().find(|(v, _)| *v == verb) {
            Some(entry) => entry.1 += 1,
            None => counts.push((verb, 1)),
        }
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(verb, n)| run_plural(verb, *n))
        .collect();
    let mut out = format!("\u{25b8} {}", parts.join(" \u{b7} "));
    if failed > 0 {
        out.push_str(&format!(" \u{b7} {failed} failed  \u{2718} {span}"));
        (out, Tone::Error)
    } else {
        out.push_str(&format!("  \u{2714} ok {span}"));
        (out, Tone::Dim)
    }
}

/// The first lines of a **failed** call's output that stay visible while the block is collapsed
/// (#336): the operator must see *why* a tool failed without expanding it.
///
/// The live output is preferred over the outcome message — a `Bash` failure carries only
/// `Exit code N` in its `ToolOutcome::Error`, while the captured stderr arrived through the live
/// output sink. A bare `Exit code N` line is dropped because the header already names it.
#[must_use]
pub fn card_error_preview(message: &str, live: &str, max: usize) -> Vec<String> {
    error_lines(message, live)
        .take(max)
        .map(str::to_string)
        .collect()
}

/// How many output lines sit **below** the [`card_error_preview`] window (#360).
///
/// The remainder and the preview must be counted from the **same** filtered stream: a preview
/// drops blank lines and the `Exit code N` line the header already names, so subtracting its
/// length from the *unfiltered* body counts those dropped lines as hidden when they are not
/// content at all — a failure whose output is mostly blank padding would advertise lines below
/// that no expansion can reveal.
#[must_use]
pub fn card_error_hidden(message: &str, live: &str, max: usize) -> usize {
    error_lines(message, live).count().saturating_sub(max)
}

/// The source and filter both [`card_error_preview`] and [`card_error_hidden`] count from, so the
/// visible window and the hidden remainder can never disagree about what a line is (#360).
fn error_lines<'a>(message: &'a str, live: &'a str) -> impl Iterator<Item = &'a str> {
    let source = if live.trim().is_empty() {
        message
    } else {
        live
    };
    source
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .filter(|line| !line.trim_start().starts_with("Exit code "))
}

/// Every line of a finished tool's output, for the expand pager (#319). Uncapped on purpose: the
/// transcript keeps the one-line badge, and the whole output is one keypress away.
#[must_use]
pub fn card_output(outcome: &ToolOutcome) -> String {
    match outcome {
        ToolOutcome::Ok { content, .. } => content.clone(),
        ToolOutcome::Error { message } => message.clone(),
        ToolOutcome::Denied { reason, .. } => format!("denied: {reason}"),
    }
}

/// The badge's line count (#319): the output's logical lines, `0` for an empty result.
#[must_use]
pub fn card_line_count(outcome: &ToolOutcome) -> usize {
    card_output(outcome).lines().count()
}

/// The expand pager's body (#319): the finished call's output in the **kind's own view** — an
/// `Edit` shows its `+`/`-` diff rather than the plain summary, and a `Read` loses its `  <n>\t`
/// gutter so the pager shows the file's content (#199's rule, carried over) — but **uncapped**,
/// because the pager scrolls where the transcript only shows the folded badge.
#[must_use]
pub fn card_body(tool: Option<&str>, outcome: &ToolOutcome) -> Vec<String> {
    let kind = ToolKind::from_name(tool);
    match outcome {
        ToolOutcome::Ok { content, data } => match kind {
            ToolKind::Read => content
                .lines()
                .map(|line| strip_read_gutter(line).to_string())
                .collect(),
            ToolKind::Edit | ToolKind::Write => edit_rows(kind, content, data.as_ref())
                .into_iter()
                .map(|row| strip_row_prefix(&row.text).to_string())
                .collect(),
            ToolKind::Bash
            | ToolKind::Grep
            | ToolKind::Glob
            | ToolKind::TodoWrite
            | ToolKind::WebFetch
            | ToolKind::EnterPlanMode
            | ToolKind::ExitPlanMode
            | ToolKind::Task
            | ToolKind::WebSearch
            | ToolKind::Unknown
            | ToolKind::AskUserQuestion => {
                let lines: Vec<String> = content.lines().map(str::to_string).collect();
                if lines.is_empty() {
                    vec!["(no output)".to_string()]
                } else {
                    lines
                }
            }
        },
        ToolOutcome::Error { message } => message.lines().map(str::to_string).collect(),
        ToolOutcome::Denied { reason, .. } => vec![format!("denied: {reason}")],
    }
}

/// Strip a `Read` line-number gutter (`  <n>\t`) — the only kind whose output carries it (#199).
fn strip_read_gutter(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i] == b' ' {
        i += 1;
    }
    let digits = i;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i > digits && i < bytes.len() && bytes[i] == b'\t' {
        &line[i + 1..]
    } else {
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ok(content: &str, data: Value) -> ToolOutcome {
        ToolOutcome::Ok {
            content: content.to_string(),
            data: Some(data),
        }
    }

    fn texts(rows: &[ToolRow]) -> Vec<&str> {
        rows.iter().map(|r| r.text.as_str()).collect()
    }

    /// #358: a run's summary row aggregates PURE kinds by verb, in first-seen order — one line for
    /// the whole run, never a row per call. Three commands + one read must not claim five rows.
    #[test]
    fn run_summary_aggregates_by_verb_in_first_seen_order() {
        let d = std::time::Duration::from_millis(250);
        let (text, tone) = run_summary(&[
            ("Read".into(), d, false),
            ("Bash".into(), d, false),
            ("Bash".into(), d, false),
            ("Bash".into(), d, false),
        ]);
        assert_eq!(text, "\u{25b8} 1 read \u{b7} 3 commands  \u{2714} ok 1.0s");
        assert_eq!(tone, Tone::Dim);
    }

    /// #358: a failed member turns the whole run's pill into an error with the failure count — the
    /// operator sees *that* something failed without expanding the run.
    #[test]
    fn run_summary_names_failures() {
        let d = std::time::Duration::from_secs(1);
        let (text, tone) = run_summary(&[
            ("Grep".into(), d, false),
            ("Bash".into(), d, true),
            ("Edit".into(), d, true),
        ]);
        assert_eq!(
            text,
            "\u{25b8} 1 search \u{b7} 1 command \u{b7} 1 edit \u{b7} 2 failed  \u{2718} 3.0s"
        );
        assert_eq!(tone, Tone::Error);
    }

    /// #358: the pluraliser survives the sibilant verbs (`search` → `searches`), so the pill never
    /// reads `2 searchs`.
    #[test]
    fn run_plural_handles_sibilants() {
        assert_eq!(run_plural("edit", 1), "1 edit");
        assert_eq!(run_plural("read", 6), "6 reads");
        assert_eq!(run_plural("search", 2), "2 searches");
        assert_eq!(run_plural("command", 3), "3 commands");
    }

    /// The acceptance seam: two kinds with the same raw content must not render the same shape.
    #[test]
    fn bash_and_grep_dispatch_to_distinct_shapes() {
        let bash = result_rows(
            Some("Bash"),
            &ToolOutcome::Ok {
                content: "RAW_LINE_ONE\nRAW_LINE_TWO".into(),
                data: None,
            },
        );
        let grep = result_rows(
            Some("Grep"),
            &ok(
                "Found 2 files\na.rs\nb.rs",
                json!({"mode": "files_with_matches", "numFiles": 2,
                       "filenames": ["a.rs", "b.rs"]}),
            ),
        );
        assert_eq!(bash[0].text, format!("{TOOL_RESULT}RAW_LINE_ONE"));
        assert_eq!(grep[0].text, format!("{TOOL_RESULT}2 files matched"));
        assert_ne!(
            bash[0].tone, grep[0].tone,
            "the kinds carry different weights"
        );
        assert!(
            !bash.iter().any(|r| r.text.contains("files matched")),
            "Bash output was classified as a Grep summary: {:?}",
            texts(&bash)
        );
        assert!(
            grep.iter().any(|r| r.text.ends_with("a.rs")),
            "Grep did not list its filenames: {:?}",
            texts(&grep)
        );
    }

    /// The `plan` kind: TodoWrite renders a checklist, never the JSON envelope.
    #[test]
    fn todowrite_renders_a_checklist() {
        let rows = result_rows(
            Some("TodoWrite"),
            &ok(
                "[x] DONE_ITEM\n[~] NOW_ITEM\n[ ] NEXT_ITEM",
                json!({"todos": [
                    {"content": "DONE_ITEM", "status": "completed", "activeForm": "done"},
                    {"content": "NOW_ITEM", "status": "in_progress", "activeForm": "now"},
                    {"content": "NEXT_ITEM", "status": "pending", "activeForm": "next"},
                ]}),
            ),
        );
        let joined = texts(&rows).join("\n");
        assert!(
            joined.contains(&format!("{TOOL_RESULT}[x] DONE_ITEM")),
            "{joined}"
        );
        assert!(
            joined.contains(&format!("{TOOL_RESULT}[~] NOW_ITEM")),
            "{joined}"
        );
        assert!(
            joined.contains(&format!("{TOOL_RESULT}[ ] NEXT_ITEM")),
            "{joined}"
        );
        assert!(
            !joined.contains("activeForm") && !joined.contains('{'),
            "the plan rendered its JSON envelope: {joined}"
        );
    }

    /// Read strips its gutter; Bash keeps the same-shaped line intact (#199).
    #[test]
    fn read_strips_the_gutter_that_bash_keeps() {
        let read = result_rows(
            Some("Read"),
            &ok(
                "1\tKEEP_TEXT",
                json!({"file": {"numLines": 1, "totalLines": 1, "startLine": 1}}),
            ),
        );
        let bash = result_rows(
            Some("Bash"),
            &ToolOutcome::Ok {
                content: "1\tKEEP_TEXT".into(),
                data: None,
            },
        );
        assert_eq!(read[0].text, format!("{TOOL_RESULT}KEEP_TEXT"));
        assert_eq!(bash[0].text, format!("{TOOL_RESULT}1\tKEEP_TEXT"));
    }

    /// A windowed Read names its range; a whole-file Read does not add a redundant row.
    #[test]
    fn a_windowed_read_names_its_range() {
        let rows = result_rows(
            Some("Read"),
            &ok(
                "2\tbravo\n3\tcharlie",
                json!({"file": {"numLines": 2, "totalLines": 5, "startLine": 2}}),
            ),
        );
        assert!(rows.iter().any(|r| r.text.contains("read 2 of 5 lines")));
    }

    /// Edit renders a diff, Write a create summary — both skip the tool's plain summary sentence.
    #[test]
    fn edit_renders_a_diff_and_write_a_summary() {
        let edit = result_rows(
            Some("Edit"),
            &ok(
                "The file /x has been updated successfully.",
                json!({"filePath": "/x", "structuredPatch": [{
                    "oldStart": 1, "lines": ["-alpha", "+overwrite"]}]}),
            ),
        );
        let joined = texts(&edit).join("\n");
        assert!(
            joined.contains("-alpha") && joined.contains("+overwrite"),
            "{joined}"
        );
        assert!(joined.contains("edited /x"), "{joined}");
        assert!(!joined.contains("The file /x"), "{joined}");

        let write = result_rows(
            Some("Write"),
            &ok(
                "File created successfully at: /new",
                json!({"type": "create", "filePath": "/new", "structuredPatch": []}),
            ),
        );
        assert_eq!(write[0].text, format!("{TOOL_RESULT}created /new"));
    }

    /// The cap and its named remainder still hold for the generic block (#199), and a kind summary
    /// row is not what gets capped.
    #[test]
    fn the_generic_block_is_capped_with_a_remainder() {
        let content: String = (1..=40).map(|n| format!("RES{n}\n")).collect();
        let rows = raw_block(&content, false);
        let joined = texts(&rows).join("\n");
        assert!(joined.contains("RES1"));
        assert!(!joined.contains("RES40"));
        assert!(joined.contains("\u{2026} +28 lines"), "{joined}");
    }

    /// #295/U6: a long single-line result (the JSON case) is folded under the call, not flush at
    /// column 0, and a very long one is truncated rather than swallowing the pane.
    #[test]
    fn a_long_single_line_row_folds_indented_and_truncates() {
        let json = format!("{{\"k\":\"{}\"}}", "x".repeat(500));
        let row = format!("{TOOL_RESULT}{json}");
        let rows = visual_rows(&row);
        assert!(rows.len() > 1, "a 500-column row must fold: {rows:?}");
        assert!(
            rows[0].starts_with(TOOL_RESULT),
            "the first row keeps the dispatcher prefix: {rows:?}"
        );
        for cont in &rows[1..] {
            assert!(
                cont.starts_with(TOOL_RESULT_CONT),
                "a fold hangs under the call, never at column 0: {cont:?}"
            );
        }
        let total = row.chars().count();
        assert_eq!(
            rows.len(),
            ROW_SHOW / ROW_WRAP,
            "only ROW_SHOW columns are drawn: {rows:?}"
        );
        assert!(
            rows.last()
                .unwrap()
                .ends_with(&format!("\u{2026} +{} chars", total - ROW_SHOW)),
            "the dropped remainder is named: {rows:?}"
        );
    }

    /// A short row is drawn exactly as the dispatcher shaped it — the fold never reshapes a
    /// summary, a diff row, or a checklist item.
    #[test]
    fn a_short_row_is_drawn_as_dispatched() {
        let rows = result_rows(
            Some("Grep"),
            &ok(
                "Found 2 files\na.rs\nb.rs",
                json!({"mode": "files_with_matches", "numFiles": 2,
                       "filenames": ["a.rs", "b.rs"]}),
            ),
        );
        for row in &rows {
            assert_eq!(
                visual_rows(&row.text),
                vec![row.text.clone()],
                "a short row must not be reshaped: {row:?}"
            );
        }
    }

    /// A header carries the kind's salient argument, and a multi-line one is folded to one row.
    #[test]
    fn call_headers_are_shaped_per_kind() {
        assert_eq!(
            call_header("Grep", &json!({"pattern": "TODO", "path": "crates"})),
            format!("{TOOL_CALL}Grep TODO in crates")
        );
        assert_eq!(
            call_header("TodoWrite", &json!({"todos": [{}, {}, {}]})),
            format!("{TOOL_CALL}TodoWrite 3 tasks")
        );
        assert_eq!(
            call_header("Bash", &json!({"command": "echo a\necho b"})),
            format!("{TOOL_CALL}Bash echo a echo b")
        );
    }

    /// #358: an unclassified tool (`sage_task` is registered under its bare name, so no kind
    /// claims it) names its most telling argument — never the whole JSON envelope, which used to
    /// wrap the header over three terminal rows.
    #[test]
    fn an_unknown_tool_header_names_its_most_telling_argument() {
        let long = "Implement #358's short tool labels so a sage_task header stops wrapping over \
                    three rows of the transcript";
        let header = call_header(
            "sage_task",
            &json!({"content": long, "memory_id": "3f2a91c4", "status": "in_progress"}),
        );
        assert!(
            header.contains("Implement #358's short tool labels"),
            "the summary field must be the label: {header}"
        );
        for absent in ["memory_id", "3f2a91c4", "in_progress", "{"] {
            assert!(
                !header.contains(absent),
                "the envelope must not leak into the header ({absent}): {header}"
            );
        }
        let args = call_args(
            "sage_task",
            &json!({"content": long, "memory_id": "3f2a91c4", "status": "in_progress"}),
        );
        assert!(
            args.chars().count() <= GENERIC_ARGS_SHOW + 1 && args.ends_with('\u{2026}'),
            "a long argument is elided, never wrapped: {args:?}"
        );
        assert!(
            !header.contains('\n'),
            "the header stays one logical row: {header:?}"
        );

        // A single-key envelope is still collapsed: the pre-#358 rule returned it verbatim, so a
        // multi-line value could break the one-row promise.
        assert_eq!(
            call_header("describe", &json!({"text": "line one\nline two"})),
            format!("{TOOL_CALL}describe line one line two")
        );
        // Nothing string-valued: compact JSON, still elided and still one row.
        let plain = call_args("custom", &json!({"count": 3, "nested": {"a": 1}}));
        assert!(plain.starts_with('{') && !plain.contains('\n'), "{plain:?}");
    }

    /// The **live** path: `ToolCallFinished` carries the wire result string, not the structured
    /// digest, so every kind must still dispatch from `content` alone.
    #[test]
    fn the_live_string_only_path_dispatches_by_kind() {
        let grep = result_rows(
            Some("Grep"),
            &ToolOutcome::Ok {
                content: "Found 2 files\na.rs\nb.rs".into(),
                data: None,
            },
        );
        assert_eq!(grep[0].text, format!("{TOOL_RESULT}Found 2 files"));
        assert_eq!(grep[0].tone, Tone::Accent);
        assert!(grep.iter().any(|r| r.text.ends_with("a.rs")), "{grep:?}");

        let count = result_rows(
            Some("Grep"),
            &ToolOutcome::Ok {
                content: "a.rs:2\nb.rs:3\n\nFound 5 total occurrences across 2 files.".into(),
                data: None,
            },
        );
        assert_eq!(
            count[0].text,
            format!("{TOOL_RESULT}Found 5 total occurrences across 2 files.")
        );

        let glob = result_rows(
            Some("Glob"),
            &ToolOutcome::Ok {
                content: "g.txt\nf.txt".into(),
                data: None,
            },
        );
        assert_eq!(glob[0].text, format!("{TOOL_RESULT}2 files found"));

        let todo = result_rows(
            Some("TodoWrite"),
            &ToolOutcome::Ok {
                content: "[x] DONE\n[~] NOW\n[ ] NEXT".into(),
                data: None,
            },
        );
        assert_eq!(
            todo[0].tone,
            Tone::Success,
            "a completed item is favourably weighted"
        );
        assert!(
            todo[1].text.contains("[~] NOW") && todo[1].tone == Tone::Accent,
            "an in-progress item keeps its marker and weight: {:?}",
            todo[1]
        );

        let write = result_rows(
            Some("Write"),
            &ToolOutcome::Ok {
                content: "File created successfully at: /new".into(),
                data: None,
            },
        );
        assert_eq!(write[0].text, format!("{TOOL_RESULT}created /new"));

        let edit = result_rows(
            Some("Edit"),
            &ToolOutcome::Ok {
                content: "The file /x has been updated successfully.".into(),
                data: None,
            },
        );
        assert_eq!(edit[0].text, format!("{TOOL_RESULT}edited /x"));

        // The same string through Bash is raw output, not a parsed summary.
        let bash = result_rows(
            Some("Bash"),
            &ToolOutcome::Ok {
                content: "Found 2 files\na.rs".into(),
                data: None,
            },
        );
        assert_eq!(bash[0].text, format!("{TOOL_RESULT}Found 2 files"));
        assert_ne!(bash[0].tone, grep[0].tone);
    }

    /// An unclassified tool keeps the pre-T-23 generic rendering — never another kind's shape.
    #[test]
    fn an_unknown_tool_falls_back_to_the_generic_block() {
        let rows = result_rows(
            Some("Mystery"),
            &ToolOutcome::Ok {
                content: "plain".into(),
                data: None,
            },
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].text, format!("{TOOL_RESULT}plain"));
    }

    /// The headless sink stays one line and picks the kind's decisive summary.
    #[test]
    fn headless_summary_is_one_line_per_kind() {
        let grep = headless_summary(
            Some("Grep"),
            &ok(
                "Found 2 files",
                json!({"mode": "files_with_matches", "numFiles": 2, "filenames": ["a", "b"]}),
            ),
        );
        assert!(grep.starts_with("2 files matched"), "{grep}");
        assert!(
            !grep.contains('\n'),
            "headless summary grew a newline: {grep}"
        );
        let bash = headless_summary(
            Some("Bash"),
            &ToolOutcome::Ok {
                content: "RAW".into(),
                data: None,
            },
        );
        assert_eq!(bash, "RAW", "Bash keeps its full output in -p");
    }

    /// #336: the collapsed header keeps the #319 `· N lines` tail (the tui-parity U6 capture pins
    /// it on the call row) and adds the LIVE expand key on a hint row beneath it.
    #[test]
    fn a_collapsed_card_header_and_hint_are_separate_rows() {
        let ok = ToolOutcome::Ok {
            content: "a\nb\nc".into(),
            data: None,
        };
        let (header, tone) = card_header("$ run", &ok, Duration::from_millis(1500), 3, None);
        assert_eq!(header, "$ run  \u{2714} ok 1.5s \u{b7} 3 lines");
        assert_eq!(tone, Tone::Success);
        assert_eq!(card_hint(3, "^O"), "\u{2026} +3 lines (^O to expand)");

        let (failed, failed_tone) = card_header(
            "$ false",
            &ToolOutcome::Error {
                message: "Exit code 7".into(),
            },
            Duration::ZERO,
            1,
            None,
        );
        assert_eq!(failed, "$ false  \u{2718} exit 7 \u{b7} 1 lines");
        assert_eq!(failed_tone, Tone::Error);
    }

    /// #360: a failed block's remainder row names the lines UNDER the visible preview, and must
    /// not bring back a per-row copy of the expand key that #358 moved to the footer.
    #[test]
    fn a_failed_card_remainder_names_what_the_preview_hides() {
        assert_eq!(card_remainder(1), "\u{2026} +1 lines below");
        assert_eq!(card_remainder(28), "\u{2026} +28 lines below");
        assert!(
            !card_remainder(3).contains("to expand"),
            "#358: the expand key is advertised once, in the footer — not on a collapsed row"
        );
        // The header's tail and the remainder are different numbers on purpose: the header counts
        // the outcome message, the remainder counts the truncated body. Here the header would say
        // `1 lines` while four body lines exist and two are hidden — the #360 mismatch.
        let hidden = card_error_preview("Exit code 7", "FIRST\nSECOND\nthird\nfourth\n", 2);
        assert_eq!(hidden.len(), 2, "two preview lines stay visible");
        assert_eq!(
            card_line_count(&ToolOutcome::Error {
                message: "Exit code 7".into(),
            }),
            1,
            "the header tail counts the MESSAGE, so it cannot name the remainder"
        );
    }

    /// #360: the remainder counts the SAME filtered stream the preview takes its window from.
    ///
    /// Counting `body.len() - preview.len()` subtracts a filtered length from an unfiltered one,
    /// so every blank line and every `Exit code N` line the preview drops is reported as hidden —
    /// a number no expansion can reveal. These arms pin the count against the filtered stream.
    #[test]
    fn a_failed_card_remainder_counts_only_real_content_lines() {
        // Pure padding around two content lines: the preview shows both, so nothing is hidden
        // even though the raw body is five lines long.
        let padded = "Exit code 1\n\nline a\n\nline b\n";
        assert_eq!(card_error_preview("Exit code 1", padded, 2).len(), 2);
        assert_eq!(
            card_error_hidden("Exit code 1", padded, 2),
            0,
            "#360: a dropped blank/exit-code line is not a hidden content line"
        );
        // The same shape with real content below the window: 2 visible, 2 hidden.
        let longer = "Exit code 1\n\none\ntwo\nthree\nfour\n";
        assert_eq!(card_error_hidden("Exit code 1", longer, 2), 2);
        assert_eq!(
            card_error_hidden("Exit code 1", "Exit code 1\n\n", 2),
            0,
            "a message with no content hides nothing"
        );
        // No live output: the preview falls back to the message, so the count must too.
        assert_eq!(card_error_hidden("Exit code 1", "   ", 2), 0);
        assert_eq!(
            card_error_hidden("Exit code 1\nalpha\nbeta\ngamma", "", 2),
            1
        );
    }

    /// #358: a result phrase rides BETWEEN the verdict and the pinned `· N lines` volume, so the
    /// header gains its result without losing the tail the `tui-parity` U6 arm pins. The `" line"`
    /// substring the live U6 assertion requires survives in every arm below.
    #[test]
    fn a_card_header_carries_its_result_before_the_pinned_line_count() {
        let ok = ToolOutcome::Ok {
            content: "a\nb\nc".into(),
            data: None,
        };
        let (header, tone) = card_header(
            "\u{00bb} grep fn run",
            &ok,
            Duration::from_millis(200),
            3,
            Some("3 matches across 2 files"),
        );
        assert_eq!(
            header,
            "\u{00bb} grep fn run  \u{2714} ok 0.2s \u{b7} 3 matches across 2 files \u{b7} 3 lines"
        );
        assert_eq!(tone, Tone::Success);

        let (red, _) = card_header(
            "$ cargo test",
            &ToolOutcome::Error {
                message: "Exit code 101".into(),
            },
            Duration::ZERO,
            118,
            Some("2 failures"),
        );
        assert_eq!(
            red,
            "$ cargo test  \u{2718} exit 101 \u{b7} 2 failures \u{b7} 118 lines"
        );

        // A denial never grows the phrase: it carries no result volume at all.
        let (denied, tone) = card_header(
            "$ rm",
            &ToolOutcome::Denied {
                reason: "nope".into(),
            },
            Duration::ZERO,
            0,
            Some("3 matches"),
        );
        assert_eq!(denied, "$ rm  \u{2298} denied");
        assert_eq!(tone, Tone::Warning);
    }

    /// #295: a card whose call ran for minutes names the span the way the status row does. Before
    /// this the header printed `123.4s` while the live row beside it printed `2m03s`, so one span
    /// read two ways in a single frame. Sub-minute spans are covered by the pinned shapes above.
    #[test]
    fn a_long_call_names_its_span_in_the_minute_form() {
        let ok = ToolOutcome::Ok {
            content: "a\nb\nc".into(),
            data: None,
        };
        let (header, _) = card_header("$ cargo test", &ok, Duration::from_millis(123_400), 3, None);
        assert_eq!(header, "$ cargo test  \u{2714} ok 2m03s \u{b7} 3 lines");

        // A run sums its members, so three calls of 100 s read `5m00s`, not `300.0s`.
        let (summary, _) = run_summary(&[
            ("Read".into(), Duration::from_secs(100), false),
            ("Read".into(), Duration::from_secs(100), false),
            ("Read".into(), Duration::from_secs(100), false),
        ]);
        assert_eq!(summary, "\u{25b8} 3 reads  \u{2714} ok 5m00s");
    }

    /// #358: the result phrase is the kind's own decisive row, and a kind with no single decisive
    /// phrase contributes NONE — so a `Read` header stays the #319 volume shape rather than
    /// restating its line count in words.
    #[test]
    fn a_card_result_summary_names_the_kinds_decisive_row() {
        let grep = ToolOutcome::Ok {
            content: "a.rs:12:fn run\nb.rs:9:fn run".into(),
            data: None,
        };
        assert_eq!(
            card_result_summary(Some("Grep"), &grep).as_deref(),
            Some("2 matching lines")
        );

        let glob = ToolOutcome::Ok {
            content: "a.rs\nb.rs".into(),
            data: None,
        };
        assert_eq!(
            card_result_summary(Some("Glob"), &glob).as_deref(),
            Some("2 files found")
        );

        let write = ToolOutcome::Ok {
            content: "File created successfully at: /tmp/x.rs".into(),
            data: None,
        };
        assert_eq!(
            card_result_summary(Some("Write"), &write).as_deref(),
            Some("created /tmp/x.rs")
        );

        let bash = ToolOutcome::Ok {
            content: "building\ntest result: ok. 18 passed; 0 failed".into(),
            data: None,
        };
        assert_eq!(
            card_result_summary(Some("Bash"), &bash).as_deref(),
            Some("18 passed")
        );

        let read = ToolOutcome::Ok {
            content: "one\ntwo".into(),
            data: None,
        };
        assert_eq!(card_result_summary(Some("Read"), &read), None);
        assert_eq!(
            card_result_summary(
                Some("Grep"),
                &ToolOutcome::Denied {
                    reason: "nope".into()
                }
            ),
            None
        );
    }

    /// #358: a `Bash` header phrase comes only from a recognised test-runner summary. Raw output —
    /// including the exact fixtures the #319/#336 contract tests use — contributes NOTHING, so "the
    /// arm returned empty" and "the arm is right" stay distinguishable observations.
    #[test]
    fn a_bash_result_summary_never_echoes_raw_output() {
        for raw in [
            "hidden_third\n",
            "passed_line_61\n",
            "{\"rows\":\"yyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyyy\"}\n",
        ] {
            let ok = ToolOutcome::Ok {
                content: raw.into(),
                data: None,
            };
            assert_eq!(card_result_summary(Some("Bash"), &ok), None, "raw: {raw}");
        }

        let passing = ToolOutcome::Ok {
            content: "running 3 tests\ntest result: ok. 3 passed; 0 failed; 0 ignored".into(),
            data: None,
        };
        assert_eq!(
            card_result_summary(Some("Bash"), &passing).as_deref(),
            Some("3 passed")
        );

        let failing = ToolOutcome::Ok {
            content: "test result: FAILED. 1 passed; 2 failed; 0 ignored".into(),
            data: None,
        };
        assert_eq!(
            card_result_summary(Some("Bash"), &failing).as_deref(),
            Some("2 failed")
        );
    }

    /// #336: a failure's first error lines are what stays visible while collapsed. The live output
    /// is preferred (it carries the stderr a `Bash` error drops), and a bare `Exit code N` is
    /// skipped because the header already names it.
    #[test]
    fn a_failed_card_previews_its_first_error_lines() {
        // No live output: the message itself is the only evidence, but a bare exit code is not
        // repeated under the header.
        assert!(
            card_error_preview("Exit code 7", "", 2).is_empty(),
            "the header already names the exit code"
        );
        assert_eq!(
            card_error_preview("Exit code 7\nboom\nboom2\nboom3", "", 2),
            vec!["boom".to_string(), "boom2".to_string()]
        );
        // Live output wins over the outcome message.
        assert_eq!(
            card_error_preview("Exit code 7", "stdout_line\nstderr_line\nthird\n", 2),
            vec!["stdout_line".to_string(), "stderr_line".to_string()]
        );
    }

    /// #431: the plan-ENTRY signal renders as its own kind — never a generic block, never the
    /// exit's "edits unlocked" line (the opposite claim). The header says `read-only`, and the
    /// approval row states what is now refused.
    #[test]
    fn enter_plan_mode_renders_as_a_read_only_entry() {
        assert_eq!(
            ToolKind::from_name(Some("EnterPlanMode")),
            ToolKind::EnterPlanMode
        );
        assert_eq!(ToolKind::EnterPlanMode.label(), "EnterPlanMode");
        assert_eq!(call_args("EnterPlanMode", &json!({})), "read-only");
        let rows = result_rows(
            Some("EnterPlanMode"),
            &ok(
                "EnterPlanMode: allowed. Read-only until the plan is approved.",
                json!({ "enterPlanMode": true }),
            ),
        );
        let rendered = texts(&rows);
        assert!(
            rendered[0].contains("read-only"),
            "the entry row must claim read-only: {rendered:?}"
        );
        assert!(
            !rendered.iter().any(|t| t.contains("edits unlocked")),
            "an ENTRY must never claim the edits were unlocked: {rendered:?}"
        );
        assert!(
            rendered
                .iter()
                .any(|t| t.contains("refused until the plan is approved")),
            "the row must state what is now refused: {rendered:?}"
        );
        // A payload-less result still renders (the wire string is the evidence).
        let bare = result_rows(
            Some("EnterPlanMode"),
            &ToolOutcome::Ok {
                content: "EnterPlanMode: allowed.".into(),
                data: None,
            },
        );
        assert!(texts(&bare)[0].contains("EnterPlanMode: allowed."));
    }
}
