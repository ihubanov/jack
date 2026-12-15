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

use crate::highlight::Kind;
use crate::permission_dialog::PermissionDialog;
use crate::question_dialog::{QuestionDialog, QuestionKey, QuestionOutcome};
use crate::rewind::{Checkpoint, RewindChoice, RewindDialog};
use crate::session_picker::{SessionChoice, SessionPicker, SessionRow};
use crate::status::{Row, TurnMetrics, WaitingOn};
use crate::theme::{Theme, Token};
use crate::tool_render::{self, Tone};
use crate::{
    ComposerKey, InputEvent, ModelChoice, ModelPicker, PermissionDecision, PermissionRequest, Ui,
    UiEvent, GRAPH_SUBTASK_LABEL,
};
use async_trait::async_trait;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Widget, Wrap};
use ratatui::Terminal;
use serde_json::Value;
use std::collections::HashMap;
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read as _, Seek as _, Stdout};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The user's turn reads as a typed command (#319): a shell-style prompt wordmark, then the
/// operator's text. Kept apart from Jack's header so a gate can assert the user's turn *with its
/// own shape* — a form the model cannot produce by quoting the prompt back in its reply.
const USER_PROMPT: &str = "operator@jack \u{276f} ";
/// Continuation indent for a **multiline** user turn (T-11) — sixteen spaces, the exact display
/// width of [`USER_PROMPT`], so a prompt spanning two lines reads as one attributed block rather
/// than welding into `line1line2` (ratatui's `Line` eats `\n`, the #186 defect).
const USER_CONT: &str = "                ";

/// #891: the label on a queued prompt's pending row. A text marker rather than dim colour alone,
/// so a plain or no-colour terminal still reads the row as waiting rather than as a sent turn.
const USER_QUEUED: &str = "(queued) ";
/// #891: the same marker once the queue was dropped — the prompt will NOT be delivered.
const USER_DROPPED: &str = "(dropped) ";
/// #891: a burst row folded into the turn above it — delivered, but not as a row of its own.
const USER_MERGED: &str = "(merged) ";

/// #891: one queued prompt's pending row, as this pane drew it.
#[derive(Clone)]
struct QueuedRow {
    /// The first transcript row of its block.
    row: usize,
    /// The exact text written there, one entry per row — the guard against a shifted row.
    written: Vec<String>,
    /// `true` once the model has received it. A cancelled turn puts a delivered prompt back on the
    /// queue (#332), so its row must then survive the cancel unmarked — re-promoted in place by
    /// the next turn instead of being left marked `(dropped)` beside a duplicate.
    delivered: bool,
}
/// Jack's turn opens with its own header line (`[jack] HH:MM:SSZ`), replacing the old
/// prose label (#319). The clock is pinned by the capture harness through
/// [`CLOCK_ENV`]; see [`header_clock`] for why the live value must not leak into a recorded grid.
const JACK_LABEL: &str = "[jack]";
/// The environment variable a capture harness sets to pin Jack's header clock. `--record` runs
/// must be byte-identical, so the wall clock is read only when nothing pinned it.
const CLOCK_ENV: &str = "JACK_TUI_CLOCK";
/// #758: the zone the display clock renders in — `local` (the default) or `utc`, matching the
/// `ui.clock` setting. Kept separate from [`CLOCK_ENV`], which pins the clock's VALUE for captures.
const CLOCK_ZONE_ENV: &str = "JACK_TUI_CLOCK_ZONE";
/// #758: the INSTANT the live clock is read at, as an epoch second count.
///
/// `CLOCK_ENV` pins the rendered STRING, which cannot testify about the zone: the same pinned text
/// is printed whatever the offset. A test that must prove "local shows 08:00, UTC shows 06:00Z"
/// for one instant has to pin the INSTANT and let the zone do the arithmetic.
const EPOCH_ENV: &str = "JACK_TUI_EPOCH";
/// The environment variable a capture harness sets to pin the **live turn's elapsed time**.
/// [`CLOCK_ENV`] pins only the header's wall-clock string; the status row's spinner frame is
/// `elapsed_ms / 120`, so a recorded grid is byte-identical only when the elapsed origin is
/// pinned too. Unset, the renderer reads its own monotonic clock as before.
const ELAPSED_ENV: &str = "JACK_TUI_ELAPSED_MS";
/// The gutter bar down the **full height** of Jack's reply (#319): the reply is a machine's output
/// block, visibly distinct from the user's typed command. Unlike the old space gutter this IS
/// copied by a drag-select — the operator's newest look supersedes #173's space-only rule for this
/// one mark, and only this mark.
const JACK_GUTTER: &str = "\u{2502} ";
/// The cells [`JACK_GUTTER`] costs an answer row. Named rather than spelled `2` at the fold site
/// because the same figure is the *content* width a folded answer row may keep (#584): the pane's
/// width minus this is what [`fold_answer_spans`] may consume before it must break.
const JACK_GUTTER_WIDTH: usize = 2;
/// A one-glyph marker for the exchange rule above a user turn; [`decorate_row`] expands it to the
/// pane width at draw time, so the transcript stores a single-row line rather than a
/// width-dependent run of glyphs.
const EXCHANGE_RULE: &str = "\u{2500}";

/// The thinking-block lead-in (`⋯`) — **T-24**. It sits in a 2-space indent, quieter than
/// Jack's answer gutter, because reasoning is context, not the answer; no frame glyph, so a
/// drag-select copies only the text (#173). Laid out beside Jack's gutter (#319).
const THINKING_PREFIX: &str = "  \u{22ef} ";

/// Continuation indent for a long reasoning row (#295/U1): a fold lands under the `⋯`, so a
/// wrapped thought reads as the same block. Same width as the prefix, so the block's left edge is
/// one straight line.
const THINKING_CONT: &str = "    ";

// The tool-call header bullet, result lead-in and continuation indent live in
// `crate::tool_render` (T-23): the per-kind dispatcher owns the row shape so the headless sink and
// the ratatui transcript draw the same rows.

/// Indent for a **fenced code block's** body (#189): the code is drawn two cells in and dim, so it
/// reads as a distinct region. A leading bar/box is deliberately NOT used — a frame glyph on a
/// transcript row is exactly what drag-select copies (#173), the same reason tool results carry no
/// gutter.
const CODE_INDENT: &str = "  ";

/// A mouse interaction routed from the terminal to the renderer (#200, #343). The renderer never
/// sees crossterm types — the CLI translates [`crossterm::event::MouseEvent`] into this.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseHint {
    /// Wheel up — scroll the transcript toward older content.
    ScrollUp,
    /// Wheel down — scroll toward the newest content.
    ScrollDown,
    /// The left button went down at a terminal cell `(column, row)`. In the transcript this starts
    /// a text selection (#343); in the composer it places the caret (#200).
    Down(u16, u16),
    /// The pointer moved with the left button held — extend the selection (#343).
    Drag(u16, u16),
    /// The left button was released — copy the selection and clear it (#343, #363).
    Up(u16, u16),
}

/// A keyboard request against the collapsible transcript blocks (#358): `Tab` / `shift+Tab` move
/// the focus marker, `Enter` toggles the block it sits on. The caller decides when these keys mean
/// this — the composer must be empty and the completion dropdown closed — so typing and Tab
/// completion keep their own meanings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockKey {
    /// Move the focus marker to the next collapsible block.
    FocusNext,
    /// Move the focus marker to the previous collapsible block.
    FocusPrev,
    /// Expand or collapse the focused block.
    Toggle,
    /// Drop the focus marker.
    Clear,
}

/// A **key-driven** scroll request (#202/operator; the wheel now also arrives as a mouse event,
/// #343). Keys remain the primary engine: the bare arrows scroll while the composer is empty and
/// shift+arrows always do, so a terminal without mouse reporting still scrolls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollCmd {
    /// One line toward older content.
    LineUp,
    /// One line toward the newest content.
    LineDown,
    /// A page toward older content.
    PageUp,
    /// A page toward the newest content.
    PageDown,
    /// Jump to the very top of the transcript.
    Home,
    /// Return to the live tail (follow the newest content).
    End,
}

/// A key routed to the **suggestion dropdown** (#213, T-52/T-53; T-54). Handled only while the
/// menu is open; the caller reports whether it consumed the key, so Up/Down fall back to scrolling
/// and Enter falls back to submitting when the menu is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuKey {
    /// Move the selection up one row.
    Up,
    /// Move the selection down one row.
    Down,
    /// Accept the selected completion.
    Accept,
    /// Tab: extend the composer to the unambiguous completion of the current source — a slash
    /// command, or a file path (a **directory** entry completes to its prefix, §12 T-54).
    Complete,
    /// Dismiss the dropdown without changing the composer.
    Dismiss,
    /// Jump the selection a page up (#253).
    PageUp,
    /// Jump the selection a page down (#253).
    PageDown,
    /// Jump the selection to the first row (#253).
    First,
    /// Jump the selection to the last row (#253).
    Last,
}

/// The composer's trailing whitespace-delimited token — the span a completion replaces (#213,
/// T-54). Commands are the whole buffer (no whitespace); a path token sits after a space.
fn trailing_token(text: &str) -> &str {
    match text.rfind(char::is_whitespace) {
        Some(i) => &text[i + 1..],
        None => text,
    }
}

/// Replace the composer's trailing token with `repl`, keeping everything before it (#213, T-54).
fn replace_trailing_token(text: &str, repl: &str) -> String {
    match text.rfind(char::is_whitespace) {
        Some(i) => format!("{}{}", &text[..=i], repl),
        None => repl.to_string(),
    }
}

/// The longest common prefix of `ms` (byte-wise, ASCII-ish identifiers), or `None` if fewer than
/// two or the prefix is empty.
fn longest_common_prefix(ms: &[String]) -> Option<String> {
    let first = ms.first()?.as_str();
    let mut end = first.len();
    for other in &ms[1..] {
        let other = other.as_str();
        end = end.min(other.len());
        while end > 0 && first[..end] != other[..end] {
            end -= 1;
        }
    }
    (end > 0).then(|| first[..end].to_string())
}

/// How many output lines a live tool card keeps on screen (#319). Fixed, so a chatty command
/// scrolls in place instead of pushing the conversation off the pane; the rest is one keypress
/// away in the expand pager.
const CARD_TAIL: usize = 4;
/// The rows a running card spends on something other than its command and its output: a top rule,
/// a bottom rule, and the labelled divider between them. The divider is drawn only once the card
/// HAS output (#832), so this is an upper bound used for sizing, not an exact height — a block is
/// `CARD_CHROME + command rows + CARD_TAIL`, which VARIES (#832 made the command multi-row), so
/// the budget below measures each block instead of assuming one height.
const CARD_CHROME: usize = 4;
/// The most **command** rows a running card will spend before the rest is capped behind a
/// `… +K lines (ctrl+o)` marker (#832).
///
/// The pane budget ([`ACTIVITY_MAX`]) is shared with the agent tree, so a command cannot have all
/// of it. Four rows reads a real multi-line command — the operator's own report was a three-line
/// `H=…`, `timeout … ssh …` and `cd …; rm -rf …` — and still leaves the output tail and a second
/// live card on screen. What the cap hides is one `ctrl+o` away, and the marker says so.
const CARD_CMD_MAX: usize = 4;
/// The most rows the pinned activity pane may take from the transcript (#319). Cards and the
/// agent tree share it; anything beyond is summarised rather than squeezing the conversation.
const ACTIVITY_MAX: u16 = 12;

/// The most rows the composer may grow to before it scrolls inside itself (#836).
///
/// It used to be one row per physical `\n`, so text typed past the right edge simply vanished and
/// the operator could not see what they were typing. It now soft-wraps; this cap is what stops a
/// long draft from eating the conversation — the box scrolls to keep the caret row visible
/// instead of growing without bound. Eight rows is the issue's own suggestion, and is a third of
/// the 24-row frame the composer is smallest expected to run in.
const COMPOSER_MAX_ROWS: u16 = 8;

/// One display row of the soft-wrapped composer (#836).
///
/// `caret_at` is `Some(col)` on AT MOST one row — the row the caret sits on — where `col` is the
/// display column the terminal cursor is parked at. Carrying the caret here, rather than
/// recomputing it at the draw, is what keeps the drawn row and the blinking cell in agreement.
#[derive(Debug)]
struct ComposerRow {
    text: String,
    caret_at: Option<u16>,
}

/// Soft-wrap one physical composer line to `width` DISPLAY columns (#836) — word-first, with a
/// hard break only inside a word longer than a whole row.
///
/// Wrapping is by display width, not char count: a CJK glyph or emoji is two cells, so counting
/// chars would let a row overrun the box by exactly those cells and clip again — the defect this
/// fixes. A break is taken at a space only where one falls, so short words stay whole instead of
/// scattering one per row.
///
/// `caret` is the caret's column within THIS line, or `None` when the caret is on another line.
/// It is carried onto the row it falls in, so a caret sitting at a wrap point lands on the
/// FOLLOWING row — where the next typed char will go — rather than at the previous row's end.
fn wrap_line(line: &str, width: u16, caret: Option<usize>) -> Vec<ComposerRow> {
    let width = width.max(1) as usize;
    let chars: Vec<char> = line.chars().collect();
    // Display column of every char boundary, plus the line's own total width at the end.
    let mut col_of: Vec<usize> = Vec::with_capacity(chars.len() + 1);
    let mut col = 0usize;
    for c in &chars {
        col_of.push(col);
        col += Span::raw(c.to_string()).width();
    }
    col_of.push(col);
    // The caret as a DISPLAY column, so it compares directly with the row budget.
    let caret = caret.map(|c| col_of[c.min(chars.len())]);

    let mut rows: Vec<ComposerRow> = Vec::new();
    let mut start = 0usize; // char index this row begins at
    let mut used = 0usize; // display width of this row so far
    let mut break_at: Option<usize> = None; // last space in this row
    let mut row_caret: Option<u16> = None;
    // Once the caret has been placed on a row it must not be placed again, or the trailing
    // row would carry a second mark and the cursor lookup would find the wrong one.
    let mut caret_placed = false;
    let mut i = 0usize;
    while i < chars.len() {
        let w = col_of[i + 1] - col_of[i];
        if used + w > width && used > 0 {
            // This row is full. Break at the last space if the row has one, else inside the word.
            let at = break_at.filter(|b| *b > start).unwrap_or(i);
            if let Some(c) = caret {
                if !caret_placed && c < col_of[at] {
                    row_caret = Some(c.saturating_sub(col_of[start]) as u16);
                    caret_placed = true;
                }
            }
            rows.push(ComposerRow {
                text: chars[start..at].iter().collect(),
                caret_at: row_caret.take(),
            });
            // A break at a space drops it; a hard break keeps the char for the next row.
            start = if chars[at] == ' ' { at + 1 } else { at };
            used = 0;
            break_at = None;
            i = start;
            continue;
        }
        if chars[i] == ' ' {
            break_at = Some(i);
        }
        used += w;
        i += 1;
    }
    if let Some(c) = caret {
        // A caret at or past this last row's end clamps onto the row rather than vanishing.
        if !caret_placed {
            row_caret = Some(c.saturating_sub(col_of[start]) as u16);
        }
    }
    rows.push(ComposerRow {
        text: chars[start..].iter().collect(),
        caret_at: row_caret,
    });
    rows
}

/// Every display row of the composer at `width` (#836) — each physical `\n` line wrapped, in
/// order, with the caret carried onto the row it falls in. Always at least one row, so an empty
/// composer still has a row to park the cursor on.
///
/// `caret` is a CHAR index, as everywhere in the composer; it is resolved to a (line, column) so
/// only the row it truly lands in is marked.
fn composer_rows(text: &str, width: u16, caret: usize) -> Vec<ComposerRow> {
    let (caret_line, caret_col) = caret_line_col(text, caret);
    let mut rows: Vec<ComposerRow> = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        let on_this = (i == caret_line).then_some(caret_col);
        rows.extend(wrap_line(line, width, on_this));
    }
    if rows.is_empty() {
        rows.push(ComposerRow {
            text: String::new(),
            caret_at: Some(0),
        });
    }
    rows
}

/// The fixed-height tail of a running card (#319): the last [`CARD_TAIL`] *display* rows of the
/// output, each folded to `inner` columns so the pane's right edge never cuts a line it could
/// have wrapped. The work is bounded whatever the output size — only the last [`CARD_TAIL`]
/// logical lines are folded, and one over-long line keeps only its own tail, marked `…` at the
/// front so the operator can see the row did not begin there.
///
/// #832: rows are padded only as far as there is output — never to a full [`CARD_TAIL`] over an
/// empty body. A card that has printed nothing is the box around its command, with no blank rows
/// under it, and it GROWS to its four-row tail as output lands. Growth stops at [`CARD_TAIL`], so
/// a chatty command still scrolls in place rather than pushing the conversation off the pane; the
/// old constant padding is what left the operator staring at empty rows the box would not use.
fn card_tail(full: &str, inner: usize) -> Vec<String> {
    let inner = inner.max(8);
    let logical: Vec<&str> = full.lines().collect();
    let first = logical.len().saturating_sub(CARD_TAIL);
    let mut rows: Vec<String> = Vec::new();
    for line in &logical[first..] {
        let chars: Vec<char> = line.chars().collect();
        let over = chars.len() > inner * CARD_TAIL;
        let kept = if over {
            chars[chars.len() - (inner - 1) * CARD_TAIL..].to_vec()
        } else {
            chars
        };
        let fold = if over { inner - 1 } else { inner };
        let segs: Vec<String> = kept
            .chunks(fold)
            .map(|c| c.iter().collect::<String>())
            .collect();
        if segs.is_empty() {
            rows.push(String::new());
        }
        for (i, seg) in segs.into_iter().enumerate() {
            if i == 0 && over {
                rows.push(format!("\u{2026}{seg}"));
            } else {
                rows.push(seg);
            }
        }
    }
    // Keep the newest CARD_TAIL rows, but do not invent blank ones (#832): a card with no output
    // yet shows none, and one with one line shows one.
    let want = rows.len().min(CARD_TAIL);
    rows.split_off(rows.len() - want)
}

/// The rows a running card's **command** takes (#832): line breaks preserved, every line folded
/// to `inner` columns, and at most [`CARD_CMD_MAX`] content rows.
///
/// The old card put the whole summary into one ratatui [`Line`], and a `Line` never breaks on
/// `\n` — so a multi-line command's lines ran together (`…/data/isiran` + `rm -f` read as
/// `/data/isiranrm -f`, a different command) and that single row was then clipped at the pane
/// edge while the box had empty rows below it. Folding happens here rather than in the paragraph
/// so the row budget is exact and a card's height is known before it is drawn.
///
/// `stamp` is the spinner and elapsed clock. It rides the FIRST row, where the old header put it,
/// so a one-line command renders exactly as before. When the rows overrun [`CARD_CMD_MAX`] the
/// remainder becomes one `… +K lines (key)` marker, named with the LIVE key (T-50); a `None`
/// hint leaves the key off rather than naming a chord that cannot be honoured.
fn card_command(
    summary: &str,
    inner: usize,
    stamp: &str,
    hint: Option<&str>,
) -> Vec<(String, bool)> {
    let inner = inner.max(8);
    let stamp_w = stamp.chars().count() + 3;
    let mut logical: Vec<&str> = summary.split('\n').collect();
    // A CRLF command would otherwise render a stray `\r` on every row.
    for line in &mut logical {
        if let Some(stripped) = line.strip_suffix('\r') {
            *line = stripped;
        }
    }
    let mut rows: Vec<(String, bool)> = Vec::new();
    for (index, line) in logical.iter().enumerate() {
        // The first row also carries the clock, so it folds that much narrower — but never below
        // a readable floor, whatever the stamp's own width came to.
        let budget = if index == 0 {
            inner.saturating_sub(stamp_w).max(8)
        } else {
            inner
        };
        if line.is_empty() {
            rows.push((String::new(), false));
            continue;
        }
        for chunk in line.chars().collect::<Vec<char>>().chunks(budget) {
            rows.push((chunk.iter().collect(), false));
        }
    }
    if let Some(first) = rows.first_mut() {
        first.0.push_str("   ");
        first.0.push_str(stamp);
    }
    // Anything that did not fit on one row — a broken command or a wrapped one — says where the
    // whole of it is, IN the box. The cap marker alone was not enough: a line that folds to two
    // rows trips no cap, and the operator was left with a command they could see was cut and no
    // stated way to reach it. The hint names the LIVE key (T-50); a `None` binding still points at
    // the transcript rather than naming a chord that does nothing.
    let folded = rows.len() > 1;
    if rows.len() > CARD_CMD_MAX {
        let hidden = rows.len() - (CARD_CMD_MAX - 1);
        rows.truncate(CARD_CMD_MAX - 1);
        rows.push((
            match hint {
                Some(key) => format!("… +{hidden} lines ({key})"),
                None => format!("… +{hidden} lines"),
            },
            true,
        ));
    }
    if folded {
        rows.push((
            match hint {
                Some(key) => format!("{key} shows the whole command"),
                None => "the whole command is in the transcript".to_string(),
            },
            true,
        ));
    }
    rows
}

/// One folded command row for a card degraded to a single line (an older live call): the head of
/// the command and its clock, so a second in-flight call keeps its identity and its liveness.
fn fold_one_command(head: &str, inner: usize, stamp: &str) -> String {
    let inner = inner.max(8);
    let budget = inner.saturating_sub(stamp.chars().count() + 3).max(8);
    let kept: String = head.chars().take(budget).collect();
    format!("{kept}   {stamp}")
}

/// One running tool call, rendered as its own tinted card in the pinned activity pane (#319).
#[derive(Debug, Clone)]
struct ToolCard {
    /// Correlates chunks/finish with the card the model opened.
    call_id: String,
    /// The one-line call header (`$ cargo test`, `» read src/lib.rs`).
    summary: String,
    /// When the call was requested — the card's clock starts here, before the permission pause,
    /// so the elapsed figure matches what the operator waited.
    started: Instant,
    /// The whole output received so far; the pager and the tail are both derived from it.
    full: String,
}

/// One sub-agent row in the pinned activity tree (#319).
#[derive(Debug, Clone)]
struct AgentRow {
    agent_id: String,
    kind: String,
    label: String,
    started: Instant,
    /// When the row stopped: `None` while it runs, `Some(_)` once it finishes (#370). The elapsed
    /// figure is measured to this instant, not to the frame clock, so a finished child reports the
    /// duration it actually took instead of its age.
    finished_at: Option<Instant>,
    /// `Some(ok)` once the child finished; `None` while it runs (the live `▖` row).
    finished: Option<bool>,
    /// Why a failed child failed, in one plain-English line (#295 U3, one layer out).
    ///
    /// `None` on a successful child and wherever the join had no reason to give, so a healthy
    /// header renders byte-identically to before this field existed.
    fail_detail: Option<String>,
    /// The child's model loop has stopped (`AgentSettled`, #433), but `AgentFinished` — the
    /// outcome, which can only fire once the §13 memory capture returned — has not arrived. Such a
    /// row no longer claims to be working: it is not what the lead waits on and it is drawn without
    /// the live mark. The verdict itself still waits for the outcome event.
    settled: bool,
    /// Child tool calls, newest last (the `├─`/`└─` rows).
    children: Vec<String>,
    /// How many tools the child has called — the tree's count figure.
    tools: usize,
}

impl AgentRow {
    /// Seconds drawn in the tree: the run's real duration once it finished, its age while live.
    fn elapsed_secs(&self) -> f64 {
        let end = self.finished_at.unwrap_or_else(Instant::now);
        end.saturating_duration_since(self.started).as_secs_f64()
    }
}

/// How many output rows one child tool call may add to its agent's transcript (#387). The view is
/// scrollable, but an unbounded capture is a memory leak in a long session; the head is what an
/// operator reads first and the full output is still in the session log.
const AGENT_OUTPUT_CAP: usize = 200;

/// How many bytes of a shell/monitor output file an opened tail reads (#772 §2).
///
/// A background shell can write unboundedly; the pane shows the newest lines, which is what the
/// operator opens the row for. The cap is read from the file's END, so it is a cost ceiling rather
/// than a slice that could stop before the newest byte.
const TAIL_BYTES: u64 = 64 * 1024;

/// How many of those bytes' lines the pane keeps. Bounded so a job that prints one enormous
/// unterminated line cannot hand the renderer a 64 KiB row.
const TAIL_LINES: usize = 400;

/// Which conversation the transcript pane shows (#387). An **agent id, not an index**: the agent
/// list is append-only and a row may vanish, so toggling on an index would silently retarget the
/// view. A vanished id degrades to main.
#[derive(Debug, Clone, PartialEq, Eq)]
enum View {
    /// The lead's (operator-facing) transcript.
    Main,
    /// One sub-agent's own transcript, by spawn id.
    Agent(String),
    /// One background shell's or armed monitor's live output tail (#772 §2).
    ///
    /// A BOXED [`TailView`] rather than a bare tuple so the newest element of the enum is not the
    /// widest. Both kinds are a tail of the file their producer already writes, so one variant
    /// serves them: only the header word and where the path came from differ.
    Tail(Box<TailView>),
}

/// One opened background row's live tail (#772 §2): the file to follow and whose row it is.
///
/// The scroll offset is the shared [`TuiUi::scroll_offset`] (`None` follows the live tail), so the
/// pane's existing scroll, pill and `End`-to-live paths apply to it unchanged and the key reader
/// needs no second notion of "pinned".
///
/// The path is the producer's own output file — the shell job's capture, the watch's
/// `output_path` — so the view shows the bytes the completion report will quote, not a second
/// buffer that could disagree with it. A row with no file (`None`) still opens, and the view says
/// so rather than pretending to be empty output.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TailView {
    /// The row's id, for the "which one" in the header and for the stop key.
    id: String,
    /// [`KIND_SHELL`](crate::KIND_SHELL) or [`KIND_MONITOR`](crate::KIND_MONITOR) — the header word.
    kind: String,
    /// The row's label, so the header names the job and not only its kind.
    label: String,
    /// The file to tail, when the producer gave one.
    output_path: Option<std::path::PathBuf>,
}

/// The scroll/follow state that belongs to ONE view (#387): main and each agent have their own, so
/// switching views preserves where each was reading. The fields mirror the `TuiUi` ones `draw`,
/// the scroll methods and the jump-to-live pill already use; a view switch loads them in memory and
/// the existing code then operates on the active view unchanged.
#[derive(Debug, Clone, Copy, Default)]
struct ViewState {
    /// Absolute wrapped-row offset from the top; `None` follows the live tail.
    scroll: Option<usize>,
    /// Output arrived while this view was pinned — raises the pill.
    unseen: bool,
    /// The conversation version the last frame of this view saw.
    seen_version: u64,
}

/// One active agent's **own** transcript (#387), captured from the child's stream so the agent
/// cycle view can render it on demand. It is deliberately independent of the lead's transcript:
/// a child's text is never folded into main's conversation (the #180 folded-report contract).
///
/// The streaming model mirrors main's — an assistant message and a reasoning block are re-rendered
/// in place from their anchor row — but kept small: the agent view needs text, reasoning, tool rows
/// and their output, not main's full markdown cache or collapsible run table.
#[derive(Debug, Default)]
struct AgentTranscript {
    /// Committed rows, in arrival order.
    lines: Vec<Line<'static>>,
    /// The assistant message streaming now, re-rendered from `assistant_start`.
    assistant_buf: String,
    assistant_start: usize,
    /// The reasoning block streaming now, re-rendered from `thinking_start`.
    thinking_buf: String,
    thinking_start: usize,
    /// The header row index of each child tool call, so its result lands beneath it.
    tool_rows: HashMap<String, usize>,
    /// Bumped on every captured change, so the view can tell "new output arrived while pinned".
    version: u64,
    /// This view's own scroll/follow state (#387).
    state: ViewState,
}

impl AgentTranscript {
    /// Commit the streaming assistant message (if any) and point the next one at the tail.
    fn finish_assistant(&mut self, theme: &Theme, fold_budget: usize) {
        if self.assistant_buf.is_empty() {
            return;
        }
        self.render_assistant(theme, false, fold_budget);
        self.assistant_buf.clear();
        self.assistant_start = self.lines.len();
    }

    /// Commit the streaming reasoning block (if any) and point the assistant at the tail.
    fn finish_thinking(&mut self, theme: &Theme) {
        if self.thinking_buf.is_empty() {
            return;
        }
        self.render_thinking(theme, false);
        self.thinking_buf.clear();
        self.assistant_start = self.lines.len();
    }

    /// Re-render the assistant buffer in place (main's #189 progressive model), attributed with
    /// Jack's label and gutter so a child's answer reads like any other answer.
    ///
    /// `fold_budget` is the same pane-derived column budget main folds at (#584), handed in by the
    /// caller rather than stored here: this view's rows are never copied through [`join_rows`], so
    /// it needs the row SHAPE and not the break kinds.
    fn render_assistant(&mut self, theme: &Theme, clipped: bool, fold_budget: usize) {
        if self.assistant_buf.is_empty() {
            return;
        }
        let message = if clipped {
            clip_streaming_tail(&self.assistant_buf)
        } else {
            self.assistant_buf.as_str()
        };
        if message.is_empty() {
            return;
        }
        // The production renderer (T-29); `render_markdown` is `#[cfg(test)]`-only. The agent
        // view keeps no block cache by design, so hand it a throwaway one. The width is the fold
        // budget the rows are drawn at (#717): a table must fit the same pane its prose folds in.
        let body =
            render_markdown_cached(message, theme, fold_budget, &mut MarkdownCache::default());
        if body.is_empty() {
            return;
        }
        let mut out: Vec<Line<'static>> = Vec::with_capacity(body.len() + 1);
        out.push(Line::from(Span::styled(
            JACK_LABEL,
            Style::default()
                .fg(theme.resolve(Token::SpeakerJack))
                .add_modifier(Modifier::BOLD),
        )));
        let gutter = Style::default().fg(theme.resolve(Token::SpeakerJackDim));
        // #584: an agent view draws into the same pane as main, so it folds at the same budget. An
        // agent transcript carries no fold table (its rows are never copied through `join_rows`), so
        // the break KIND is not recorded here — only the row shape matters.
        for line in body {
            for (row, _kind) in fold_answer_spans(&line.spans, fold_budget) {
                let mut spans: Vec<Span<'static>> = vec![Span::styled(JACK_GUTTER, gutter)];
                spans.extend(row);
                out.push(Line::from(spans));
            }
        }
        if self.assistant_start <= self.lines.len() {
            self.lines.truncate(self.assistant_start);
        }
        self.lines.extend(out);
        self.version = self.version.wrapping_add(1);
    }

    /// Re-render the reasoning buffer in place, dimmed (T-24), expanded so the view shows what the
    /// child actually thought rather than a collapsed placeholder.
    fn render_thinking(&mut self, theme: &Theme, clipped: bool) {
        if self.thinking_buf.is_empty() {
            return;
        }
        let text = if clipped {
            clip_streaming_tail(&self.thinking_buf)
        } else {
            self.thinking_buf.as_str()
        };
        if text.is_empty() {
            return;
        }
        let lines = thinking_lines(text, false, theme, None);
        if self.thinking_start <= self.lines.len() {
            self.lines.truncate(self.thinking_start);
        }
        self.lines.extend(lines);
        self.version = self.version.wrapping_add(1);
    }

    /// Commit a tool call header row (the same one-line summary the pinned tree uses) and remember
    /// where it is, so the result can be appended directly beneath it.
    fn push_tool_call(&mut self, call_id: &str, summary: &str, theme: &Theme, fold_budget: usize) {
        self.finish_thinking(theme);
        self.finish_assistant(theme, fold_budget);
        let style = Style::default().fg(theme.resolve(Token::DimDetail));
        self.lines
            .push(Line::from(Span::styled(format!("  {summary}"), style)));
        self.tool_rows
            .insert(call_id.to_string(), self.lines.len() - 1);
        self.assistant_start = self.lines.len();
        self.version = self.version.wrapping_add(1);
    }

    /// Append a tool call's result beneath its header. The call header is the last row of the
    /// block (the child is paused while the tool runs), so truncating there drops any previous
    /// rendering of this result rather than duplicating it.
    fn push_tool_output(&mut self, call_id: &str, content: &Value, is_error: bool, theme: &Theme) {
        let Some(&row) = self.tool_rows.get(call_id) else {
            return;
        };
        if row >= self.lines.len() {
            return;
        }
        self.lines.truncate(row + 1);
        self.lines
            .extend(agent_output_lines(content, is_error, theme));
        self.assistant_start = self.lines.len();
        self.version = self.version.wrapping_add(1);
    }
}

/// Render a child tool call's result as `↳` rows, dimmed on success and red on failure. Bounded by
/// [`AGENT_OUTPUT_CAP`]; the final row says how many lines it did not draw.
fn agent_output_lines(content: &Value, is_error: bool, theme: &Theme) -> Vec<Line<'static>> {
    let text = match content {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    };
    let style = Style::default().fg(if is_error {
        theme.resolve(Token::Error)
    } else {
        theme.resolve(Token::DimDetail)
    });
    let prefix = tool_render::TOOL_RESULT;
    let mut logical: Vec<&str> = text.lines().collect();
    if logical.is_empty() {
        logical.push("");
    }
    let total = logical.len();
    let keep = total.min(AGENT_OUTPUT_CAP);
    let mut out: Vec<Line<'static>> = logical[..keep]
        .iter()
        .map(|line| Line::from(Span::styled(format!("{prefix}{line}"), style)))
        .collect();
    if total > keep {
        out.push(Line::from(Span::styled(
            format!("{prefix}\u{2026} {} more lines", total - keep),
            style,
        )));
    }
    out
}

/// The full output of one finished card, open in the expand pager (#319).
#[derive(Debug, Clone)]
struct CardPager {
    title: String,
    lines: Vec<String>,
}

/// One entry of the model's task list (#295 gap 4), captured from a `TodoWrite` call's arguments.
///
/// Kept verbatim: `content` is what the model wrote and `status` is one of the three the tool
/// documents (`pending`, `in_progress`, `completed`). An unrecognised status renders as pending
/// rather than being dropped, so a newer tool spelling shows up as an item instead of vanishing.
#[derive(Debug, Clone)]
struct TaskItem {
    content: String,
    status: String,
}

/// One finished tool call inside a [`ToolRun`] (#358).
#[derive(Debug, Clone)]
struct ToolMember {
    /// The call's own header row (`$ cargo test  ✔ ok 0.4s · 3 lines`).
    header: Line<'static>,
    /// The result rows, each behind the `↳` lead-in — the call's expanded detail.
    body: Vec<Line<'static>>,
    /// The first error lines that stay visible while the run is collapsed (#336).
    error_preview: Vec<Line<'static>>,
    /// The failed call's remainder row — `… +N lines below`, `N` being the output lines under the
    /// preview (#360). `None` for a success and for a failure whose whole output fits in the
    /// preview: there is no remainder to name.
    ///
    /// It lives on the member rather than in the header because the truncation happens *here*, in
    /// the collapsed shape — and because the header's `· N lines` tail is a different number
    /// (`card_line_count` of the outcome), which #360 measured at 1 against a real remainder of 3.
    /// The expand key is not repeated here: #358 advertises it once, in the footer.
    remainder: Option<Line<'static>>,
    /// The tool's name (`Read`, `Bash`, …) — the run summary counts verbs by it.
    name: String,
    /// Whether the call failed — the summary's `· 1 failed`.
    failed: bool,
    /// How long the call took, summed for the run's `12.4s`.
    elapsed: Duration,
    /// Reasoning that arrived between this call and the one before it (#358).
    ///
    /// A single collapsed `▸ thought` row used to end adjacency, so a turn of eight calls with a
    /// thought between each drew eight summary rows instead of one — the operator's complaint
    /// (done-when (a): *one* summary row). The run absorbs those blocks: collapsed it stays one
    /// row, and expanding it draws the thoughts back in their place.
    pre: Vec<ThinkingBlock>,
}

/// A **run** of consecutive tool calls between two pieces of Jack's prose (#358) — the transcript's
/// one collapsible unit for tool activity.
///
/// The operator's problem was density: eight calls between two sentences drew sixteen rows and the
/// conversation drowned. A run of one keeps the call's own header (the #319/#336 shape, which the
/// `tui-parity` U6 arm measures); a run of several draws ONE summary row —
/// `▸ 6 reads · 2 searches · 1 edit  ✔ 12.4s` — with failures called out on it.
///
/// As with a thinking block (T-24), the transcript is a flat `Vec<Line>`: the rows for the form in
/// force are spliced in place, so no block is ever drawn twice and the persisted session log is
/// untouched by a collapse.
#[derive(Debug, Clone)]
struct ToolRun {
    /// First transcript row of the run.
    start: usize,
    /// Rows the run currently occupies in the transcript.
    len: usize,
    /// The calls in order.
    members: Vec<ToolMember>,
    /// Collapsed: one summary row, plus any failed member's first error lines.
    collapsed: Vec<Line<'static>>,
    /// Expanded inline: the summary row and the first [`INLINE_CAP`] result rows.
    inline: Vec<Line<'static>>,
    /// The full detail — every member's header and body. The `ctrl+o` view splices this in.
    full: Vec<Line<'static>>,
    /// Whether the transcript currently holds the expanded (inline) form.
    expanded: bool,
}

/// A row-count budget for an **inline** expansion (#358): enough to read a file head or a diff
/// hunk, not enough to bury the conversation. The rest is a `… +M lines` row, and `ctrl+g` still
/// opens the last call's whole output in the pager.
const INLINE_CAP: usize = 12;

/// A sub-agent label for the tree: one line, at most 40 cells, with an ellipsis when clipped.
fn truncate_label(label: &str) -> String {
    let first = label.lines().next().unwrap_or("").trim();
    if first.chars().count() <= 40 {
        return first.to_string();
    }
    let mut out: String = first.chars().take(39).collect();
    out.push('\u{2026}');
    out
}

/// A committed thinking block's footprint in the transcript (**T-24**).
///
/// The transcript is a flat `Vec<Line>`, so to let `Ctrl-R` expand a block after it finished there
/// is no substitute for keeping its source text and the row range it currently occupies: the toggle
/// splices the new rendering into that range and shifts every later block's `start` by the delta.
#[derive(Debug, Clone)]
struct ThinkingBlock {
    /// First transcript row of the block.
    start: usize,
    /// Rows the block currently occupies (1 when collapsed, one per line when expanded).
    len: usize,
    /// The block's source text, re-rendered on a toggle.
    text: String,
    /// How long the model spent reasoning — the collapsed row's `▸ thought 42s` (#358).
    elapsed: Option<Duration>,
    /// Whether THIS block is drawn collapsed (#358). Defaults to the session preference at commit
    /// time; a click or Tab+Enter flips only this block, while `ctrl+r` sets them all.
    collapsed: bool,
}

/// #685: the notice row a run of repeats is currently rewriting.
///
/// Notices report *about* the session (a monitor's poll, a retry, a child starting), so a source
/// that keeps reporting must cost one row rather than one row each. `shown` is the exact text last
/// written: [`TuiUi::splice_block`] shifts rows when a tool card or reasoning block collapses, so a
/// stored index alone is not evidence the row is still ours.
#[derive(Debug, Clone)]
struct NoticeGroup {
    /// The transcript row currently holding the group.
    row: usize,
    /// The source key ([`crate::notice::source_key`]) two notices must share to collapse together.
    /// `None` for a row that only a retry ladder reuses, or for an unlabelled one-off notice.
    key: Option<String>,
    /// Whether this row is a model-call retry step, which attempt k rewrites in place.
    retry: bool,
    /// The exact row text last written — the staleness check.
    shown: String,
    /// How many notices this row stands for.
    count: usize,
}

/// #685: one notice row's FULL, unredacted message, for the full-detail view (#336).
///
/// The default view redacts (a path becomes its file name, a uuid `<id>`); the detail the issue
/// requires to stay reachable lives here, keyed by the row it occupies, so the expanded draw can
/// restore it without touching the stored transcript.
#[derive(Debug, Clone)]
struct NoticeBlock {
    /// First transcript row of the notice.
    start: usize,
    /// Rows the notice occupies — always 1: a notice is one line by contract.
    len: usize,
    /// The message exactly as the emitter sent it.
    full: String,
}

/// Which collapsible block a click or a focus step addresses (#358): an index into `tool_runs` or
/// into `thinking_blocks`. Both tables are append-only, so an index stays valid for the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockRef {
    /// A run of finished tool calls.
    Run(usize),
    /// One reasoning block.
    Think(usize),
}

/// The collapsed-row bullet of a reasoning block (#358).
const THINK_GLYPH: char = '\u{25b8}';
/// The bullet the focused block wears (#358): same width as every other bullet, so the focus
/// marker never changes a row's wrapped height.
const FOCUS_GLYPH: char = '\u{25b6}';

/// A selection endpoint in **transcript** coordinates (#351): the logical transcript line, the
/// soft-wrap row inside it, and the column inside that wrapped row. Transcript coordinates are what
/// makes a selection survive a scroll: the anchor names content, not a screen row, so the tinted
/// range moves with the text and the copy can read a span that is no longer on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SelectionPoint {
    /// Index into the transcript's logical lines.
    line: usize,
    /// The wrapped row within that line (0 = the line's first row).
    wrap: u16,
    /// Column within the wrapped row.
    col: u16,
}

/// A transcript selection (#343, anchored by #351): two endpoints in transcript coordinates. The
/// order they were dragged in is irrelevant; consumers sort them by [`SelectionPoint`]'s derived
/// order, which is reading order.
#[derive(Debug, Clone, Copy)]
struct Selection {
    /// Where the drag began.
    anchor: SelectionPoint,
    /// The moving end of the drag.
    focus: SelectionPoint,
}

/// One visible transcript row as last drawn (#343): one cell symbol per terminal column, plus
/// whether the row continues the previous row's logical line (a soft wrap) and where the row sits
/// in the transcript (#351), so a screen position can be mapped back to content.
struct SelectionRow {
    /// The transcript line this row was drawn from (#351).
    line: usize,
    /// The wrapped row inside that line: 0 is the line's own first row (#351).
    wrap: u16,
    /// One entry per pane column. An empty symbol (the continuation cell of a wide glyph) is kept
    /// as [`CELL_CONTINUATION`] so a column index still addresses the same cell.
    cells: Vec<char>,
    /// True when this row is a wrapped continuation — the copy joins it to the previous row with
    /// no newline.
    continuation: bool,
    /// How this row's transcript line relates to the row above it (#295/U8, #584). [`FoldKind::Line`]
    /// for an ordinary row, and for a **fold continuation** the kind of break the answer renderer
    /// took, which the copy restores. A continuation is still part of the line above it, so it also
    /// skips the gutter cells the renderer prefixed (#343).
    fold: FoldKind,
}

/// How a transcript row continues the row above it (#584). Replaces a bare `fold: bool` (#295/U8):
/// the answer renderer used to break ONLY at the row budget, a hard split whose halves the copy
/// glued back together with no separator. Breaking at word boundaries means a break can now land on
/// whitespace, and a copy that glued THAT back would silently weld two words — so the kind of break
/// travels with the row and [`join_rows`] restores exactly what the break consumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum FoldKind {
    /// The row is its own logical line: the copy puts a newline before it (if it is not the first
    /// selected row) and no gutter needs skipping.
    #[default]
    Line,
    /// A fold continuation whose break landed on a run of whitespace. The renderer consumed that
    /// run, so the copy restores exactly one space — the separator the operator read on screen.
    Word,
    /// A fold continuation whose break had no whitespace to land on: a single token longer than the
    /// whole row budget. Nothing was consumed, so the copy restores nothing and the token comes back
    /// as one unbroken run through OSC 52 (#343).
    Hard,
}

impl FoldKind {
    /// Whether this row is a fold continuation of the row above it at all — the test the gutter
    /// skip and the "no newline" join both key on.
    fn is_continuation(self) -> bool {
        !matches!(self, FoldKind::Line)
    }
}

/// The placeholder kept for a wide glyph's continuation cell, so `cells` stays one entry per pane
/// column and a mouse column maps straight to it. Dropped when the text is copied.
const CELL_CONTINUATION: char = '\u{0}';

/// The transcript pane as last drawn (#343) — the geometry a mouse selection is resolved against.
struct SelectionView {
    /// The pane's absolute rectangle.
    area: Rect,
    /// The visible rows, top first.
    rows: Vec<SelectionRow>,
}

/// #692: the transcript/fold pair [`TuiUi::draw`] reuses across frames, keyed by the version it
/// was taken at. Named so the field's type stays legible (and under `clippy::type_complexity`).
type Snapshot = (u64, Arc<Vec<Line<'static>>>, Arc<Vec<FoldKind>>);

/// The interactive renderer: a transcript pane over a one-line status bar.
///
/// Generic over the ratatui [`Backend`] so it can drive the real terminal
/// ([`CrosstermBackend`], via [`TuiUi::crossterm`]) or an in-memory
/// [`ratatui::backend::TestBackend`] in tests.
pub struct TuiUi<B: Backend> {
    terminal: Mutex<Terminal<B>>,
    /// The scrollback transcript, as styled ratatui lines.
    transcript: Mutex<Vec<Line<'static>>>,
    /// One [`FoldKind`] per [`TuiUi::transcript`] row (#295/U8, #584): [`FoldKind::Line`] for an
    /// ordinary row, and for a **fold continuation** how the answer renderer broke the row — at
    /// whitespace or inside an over-long token. The pane draws such a row under the answer's gutter,
    /// but the copy path must rejoin it to the row above without those gutter cells and with only
    /// the separator the break actually consumed, or a long answer copies as several lines with `│ `
    /// embedded (#343) — or, worse, welds two words together.
    ///
    /// Lockstep with `transcript`: every mutation writes both, always taking the transcript guard
    /// first, so nothing ever takes this one first. Readers use `get(..).copied().unwrap_or_default()`,
    /// so a table that somehow lags degrades to "no fold rows" rather than breaking the copy path.
    fold_rows: Mutex<Vec<FoldKind>>,
    /// #692: the last `(transcript_version, transcript, fold_rows)` triple [`TuiUi::draw`] read.
    ///
    /// `draw` deep-cloned BOTH tables on every frame and then painted only the visible window, so
    /// a frame that changed nothing still paid for the whole history — the per-frame cost the issue
    /// reports on a long-lived lane. Every mutation bumps [`TuiUi::transcript_version`], so an
    /// unchanged frame reuses this snapshot by bumping a refcount instead of copying.
    snapshot: Mutex<Option<Snapshot>>,
    /// #584: the **inner width** of the transcript pane as last drawn, in cells. An answer row is
    /// folded at `min(ROW_WRAP, this - JACK_GUTTER_WIDTH)`, so the break lands inside the pane
    /// instead of letting the paragraph soft-wrap the remainder at column 80 and cut a word there.
    /// The constant alone could not do this: `ROW_WRAP` (96) exceeds an 80-column pane's content
    /// width (~78), so at 80 columns every fold row soft-wrapped again and the word-aware fold was
    /// unreachable.
    ///
    /// `0` means no frame has been drawn yet (unit tests, headless paths), and the fold falls back
    /// to `ROW_WRAP` — today's behaviour — rather than folding every row to nothing.
    answer_width: Mutex<u16>,
    /// Bumped on every transcript mutation (append / in-place re-render). Paired with the pane
    /// width it keys [`TuiUi::line_heights`], so the wrapped-height cache is rebuilt only when the
    /// content or the width actually changed (T-20/T-22).
    transcript_version: Mutex<u64>,
    /// `transcript_version` + pane width that [`TuiUi::line_heights`] was computed against. A
    /// mismatch (an edit, a resize) triggers a rebuild, so the heights never go stale.
    heights_key: Mutex<(u64, u16)>,
    /// The wrapped height (in terminal rows) of each transcript line at `heights_key`'s width.
    /// Lets [`TuiUi::draw`] build and measure only the lines inside the viewport instead of
    /// re-wrapping the whole history every frame (T-20/T-22).
    line_heights: Mutex<Vec<u16>>,
    /// #478: `(width, valid_prefix)` — how many **leading** entries of [`TuiUi::line_heights`] are
    /// still correct at that width. The version key alone made every streaming delta a cache miss,
    /// so each frame re-wrapped the entire conversation; that is the scaling term this bounds.
    /// An append leaves every existing row valid (so the prefix stands), an in-flight re-render
    /// leaves everything before the block it rewrites valid, and only an edit that can touch any
    /// row resets it to zero.
    heights_valid: Mutex<(u16, usize)>,
    /// The status line (turn / stop reason, for now).
    status: Mutex<String>,
    /// The active turn, if one is in flight (#12, T-09/T-32): `(turn_id, live metrics)`. `None`
    /// between turns, which is what selects the **idle** row. Pushed by the runner's turn loop —
    /// the renderer cannot know a turn's id or its token count on its own — so this is the one
    /// input that turns the bottom row from a stop label into a live spinner.
    working: Mutex<Option<(u64, TurnMetrics)>>,
    /// #767: the last turn ENDED and the operator is now the next actor — drawn as `waiting for you`
    /// on the idle row. Without it a session that stopped too early was indistinguishable from a
    /// finished one, which is the reported defect: the operator saw "Next is the X" and sat idle
    /// reading the screen as busy. Set by `TurnFinished`, cleared by `TurnStarted`, so the flag can
    /// never outlive the state it names.
    waiting_for_you: Mutex<bool>,
    /// Wall-clock start of the active turn, so the working row's **elapsed** column ticks on every
    /// redraw without a periodic timer task. Paired with [`TuiUi::working`]; cleared when the turn
    /// ends. Elapsed is a *measurement* the renderer owns (it is the clock holder); token counts
    /// are the runner's to push.
    turn_started: Mutex<Option<Instant>>,
    /// A per-instance elapsed pin in milliseconds, **test builds only** (#437). The clock is the
    /// renderer's own (`turn_started` + the wall clock), which makes "six minutes passed" cost six
    /// minutes in a test — and [`ELAPSED_ENV`] cannot help there because it is PROCESS-global, so a
    /// parallel test's frame would show this test's figure (#437's regression test needs both a
    /// long turn and isolation from its neighbours). Setting this overrides the wall clock for this
    /// renderer alone; it is compiled out of the shipped binary.
    #[cfg(test)]
    elapsed_pin: Mutex<Option<u64>>,
    /// #437: tool calls executing right now, counted from `ToolCallStarted`/`ToolCallFinished`.
    /// A foreground command produces **no** other event while it runs, so the row's verb said what
    /// the idle model was doing (`Thinking… 50m36s`, frozen for six minutes) and the elapsed
    /// column could not be recomputed — nothing redrew. `0` is every ordinary frame; a non-zero
    /// count is what makes the row name the command and what lets the driver's tick keep it live.
    tools_in_flight: Mutex<usize>,
    /// #478: the minimum interval between frames painted for a *streamed* delta, or `None` for
    /// "paint every event".
    ///
    /// A frame's cost is text measurement — `heights` re-measures every transcript line and
    /// `paint_transcript_pane` re-wraps the visible rows — and `emit` pays it per event. On the
    /// measured fleet host profile that made main-thread CPU linear in the model's delta rate (~2 ms
    /// per delta, 99% of a core at 500/s). Holding streamed deltas to this interval turns that
    /// law back into a fixed budget.
    ///
    /// `None` is [`TuiUi::new`]'s default, so a `TestBackend` unit test still sees every event
    /// land; [`TuiUi::crossterm`] installs the real budget and [`TuiUi::set_frame_budget`] overrides.
    ///
    /// #472: the same budget governs the CHILD's high-frequency events (`AgentTextDelta`,
    /// `AgentThinkingDelta`, `AgentToolCall`, `AgentToolOutput`). They are the reason the child
    /// panel still flapped after its rows were made compact: a busy child produced several of them
    /// a second and each one painted. A child's lifecycle edges are NOT budgeted.
    frame_budget: Mutex<Option<Duration>>,
    /// #478: when a budgeted delta last painted, so the budget can be enforced. One clock for the
    /// lead's stream and the children's: the budget is a property of the TERMINAL (how often it can
    /// usefully be handed a frame), not of which stream the pixels came from.
    stream_frame_at: Mutex<Option<Instant>>,
    /// #478: a streamed delta (the lead's or, since #472, a child's) painted no frame but changed
    /// state, so a frame is OWED.
    ///
    /// Holding a delta to the budget is only safe if something paints the frame it skipped: the
    /// transcript it just re-rendered must reach the terminal. The protocol's terminal events
    /// (`AssistantTextDone`, `ThinkingDone`, `ToolCallFinished`, `TurnFinished`) all paint, but the
    /// frame that carries a delta has to arrive on its OWN, mid-stream, or a gate that waits for
    /// the streamed text (T-18, `tui_pty.rs` gate36) sees the previous frame instead. `tick` reads
    /// this flag, so an owed frame paints within one driver tick without a repaint per delta.
    stream_pending: AtomicBool,
    /// #478: a streamed delta changed the assistant/thinking buffer but has NOT been rendered.
    ///
    /// The frame budget alone bounded only the *paint*. The expensive part — re-rendering the whole
    /// in-flight message (`render_markdown_cached` over the entire buffer) and rebuilding the
    /// transcript — still ran on **every** delta in the event arm, and a held delta threw the
    /// result away. So the budget capped the frame rate while the work stayed per-event: at 500
    /// deltas/s the renderer still did 500 full markdown re-renders a second to paint 60 of them.
    ///
    /// The delta arms now only raise this flag, and the render happens where the paint actually
    /// does ([`TuiUi::flush_stream_render`], called from `draw`). Nothing a held delta did is lost:
    /// the buffer it pushed into is the input to that one deferred render.
    render_dirty: AtomicBool,
    /// #478: frames painted since construction, so the guard test can assert a burst of streamed
    /// deltas is bounded by the frame budget rather than by the number of deltas.
    #[cfg(test)]
    frames_painted: AtomicU64,
    /// #478: assistant/thinking renders performed since construction. `frames_painted` bounds the
    /// PAINT; this bounds the WORK. Holding a delta to the budget is only a fix if the re-render
    /// travels with it, and this counter is what makes that claim testable.
    #[cfg(test)]
    renders: AtomicU64,
    /// #478: transcript lines re-wrapped since construction. This is the scaling half of the same
    /// guard: the render counter above bounds the markdown work, this one bounds how much of the
    /// conversation a single frame re-measures. A frame that reuses the cached prefix adds only the
    /// lines that actually changed.
    #[cfg(test)]
    heights_measured: AtomicU64,
    /// #471: background monitors still live in this session, pushed by the runner's
    /// `MonitorsChanged`. `0` draws nothing. The count is the session's (the monitor sink's
    /// registry), not a number the renderer could derive from its own rows.
    monitors: Mutex<usize>,
    /// #819: SCHEDULES armed by this session, pushed by the runner's `SchedulesChanged`. Unlike
    /// every other count on the run cell these are not running — they are waiting — so the cell is
    /// drawn at rest from this value, which is what stops a session that promised a later look from
    /// looking idle.
    schedules: Mutex<usize>,
    /// #685: the newest notice that landed while a turn was RUNNING, drawn on the status row.
    ///
    /// The pane used to learn about a background report only once its turn had ENDED, so a
    /// monitor that finished during a long turn looked silent. The turn loop pushes the newest
    /// queued report here from its own tick, and `TurnFinished` clears it.
    live_notice: Mutex<Option<String>>,
    /// #299 part C: a notice that OUTLIVES the turn that set it — the "update available" reminder.
    ///
    /// Kept apart from [`Self::live_notice`] because that one is cleared by `TurnFinished`, and an
    /// update reminder is not this turn's business: it belongs to the session and stands until the
    /// operator restarts.
    ambient_notice: Mutex<Option<String>>,
    /// #835: the marquee's frame counter, advanced by [`Self::marquee_tick`] while a live notice
    /// overflows the bar. A COUNTER and not an elapsed clock so a scripted renderer can step the
    /// animation deterministically; the offset is derived from it by [`marquee_window`].
    marquee_frame: AtomicU64,
    /// #782: the pool the main thread is blocked on, as `(subtasks still open, their tool calls,
    /// when the wait started)`. Set when the turn loop is about to block on the round and cleared
    /// when it returns, so it is present for exactly the wait it describes — a wait with no arm
    /// draws nothing, and the row never claims one that is over.
    ///
    /// These numbers are the CORE's, shared by `Arc` and not pushed as events: the pool blocks the
    /// turn thread inside one call, so there is no point between the arming and the return at which
    /// an event could be carried. The ticker reads them live on every repaint.
    pool_wait: std::sync::Arc<crate::PoolWait>,
    /// #295 gap 2: detached children (a `run_in_background` shell or subagent) still live in this
    /// session, pushed by the runner's `BackgroundTasksChanged`. `0` draws nothing. The count is the
    /// task registry's — the renderer sees a background child's start event and then nothing until
    /// it reports, so it could not derive a live count from its own rows.
    background_tasks: Mutex<usize>,
    /// #798: the persistent memory-hold marker (`mem: HELD xN`), pushed by the memory sink while
    /// the SAGE gate keeps holding writes. `None` clears it on the first commit again. It is state,
    /// not a notice: the bug was 1,451 writes held over weeks behind a once-per-turn line that
    /// scrolled away, so the row has to carry it for as long as it is true.
    memory_hold: Mutex<Option<String>>,
    /// #798: the session-start memory health fact for the banner, set once when the startup vitals
    /// pass finds the judge DOWN. Only the banner reads it, and only a `FAIL` ever sets it, so a
    /// healthy session's banner is unchanged.
    memory_health: Mutex<Option<String>>,
    /// #295 gap 2b: the live detached children THEMSELVES, pushed alongside the count by the same
    /// `BackgroundTasksChanged` event. The count alone told the operator how many were running and
    /// never what they were; this is the list `ctrl+b` draws. Empty means nothing is detached, which
    /// suppresses both the key hint and the panel — the dead-key rule (#145/T-50), exactly as the
    /// task list's own state does (#295 gap 4).
    background_rows: Mutex<Vec<crate::BackgroundTaskRow>>,
    /// #617: the live `Monitor` watches as rows, pushed on the SAME `MonitorsChanged` event as
    /// their count. A monitor is deliberately not a `TaskRegistry` entry (see `monitor_relay`), so
    /// `background_rows` above never carries one; the panel draws these beside the detached
    /// children so a watch is visible under the `description` it was armed with. Held apart from
    /// `background_rows` because the two are pushed by different producers and must not overwrite
    /// each other's list.
    monitor_rows: Mutex<Vec<crate::BackgroundTaskRow>>,
    /// #133: when the chip's dots last (re)started, for the idle case — the main spinner reads the
    /// TURN's clock, but there is no turn in flight then. Re-armed after a frame with nothing
    /// animating, so a session that goes quiet for an hour and then starts a shell does not resume
    /// mid-fade. A cell rather than a counter, so the mark is a pure function of elapsed time
    /// exactly as the main spinner's is.
    chip_anim_since: Mutex<Option<Instant>>,
    /// Whether the background-task list is open (#295 gap 2b). It replaces the frame, like the
    /// task list and the card pager, rather than overlaying a chat row.
    background_list_open: Mutex<bool>,
    /// #617: which row of the background-task panel the operator has selected. Only an OPEN panel
    /// uses it; the up/down keys move it and the stop key acts on it, so one named watch can be
    /// ended without ending the others. Clamped to the live row set on every push.
    background_selected: Mutex<usize>,
    /// #295 gap 5: how many earlier messages the last **request** folded away — on disk, off the
    /// wire — pushed by the core's `TurnObserver::history_folded` as `HistoryFolded`. `0` draws
    /// nothing, so a session that never folded renders exactly as before. The renderer cannot
    /// derive this from its own transcript: it holds the whole conversation, so a folded session
    /// and a short one paint identically without the figure.
    folded_history: Mutex<usize>,
    /// The model's **context window** in tokens (#431, T2-5), so the live row can paint the used
    /// percentage the statusline payload defines (`used_percentage`). Set once by the runner
    /// ([`TuiUi::set_context_window`]); `None` means the window is not declared — the row then
    /// paints no percentage rather than one derived from an unmeasured shipped assumption.
    context_window: Mutex<Option<u64>>,
    /// `call_id` → tool name, so a result can be rendered per tool (Edit/Write → a diff, #74).
    tool_names: Mutex<HashMap<String, String>>,
    /// Running tool cards (#319), oldest first — the pinned activity pane draws them.
    tool_cards: Mutex<Vec<ToolCard>>,
    /// Full outputs of finished cards, keyed by `call_id`, so `ctrl+g` can open any of them.
    finished_cards: Mutex<HashMap<String, CardPager>>,
    /// Finished tool **runs** in transcript order (#336, #358): consecutive calls between two
    /// pieces of prose, each with the rows it expands to. The transcript stores the form in force;
    /// the `ctrl+o` view splices every run's full detail in place.
    tool_runs: Mutex<Vec<ToolRun>>,
    /// When the live reasoning block's first delta arrived (#358), so its collapsed row can name
    /// how long the model thought. Cleared when the block is sealed.
    thinking_started: Mutex<Option<Instant>>,
    /// The collapsible block the keyboard focus marker sits on (#358), if any. Set by `Tab`,
    /// `shift+Tab` and a click; `Enter` toggles the block it names.
    focus: Mutex<Option<BlockRef>>,
    /// The most recently finished card id — what `ctrl+g` opens.
    last_finished_card: Mutex<Option<String>>,
    /// The card currently open in the expand pager, if any (#319).
    card_pager: Mutex<Option<CardPager>>,
    /// Scroll offset (rows from the top) in the card pager.
    card_pager_scroll: Mutex<u16>,
    /// The model's **current** task list (#295 gap 4) — the latest `TodoWrite` checklist, captured
    /// from the call's own arguments.
    ///
    /// Before this the checklist existed only as a plan row in the transcript: it scrolled away,
    /// and asking "what is still open?" meant scrolling back to it. The list is kept here so
    /// `ctrl+t` can draw it at any time. Empty means the model has never written one, which draws
    /// no key and no panel — a session that never uses `TodoWrite` is byte-identical to before.
    tasks: Mutex<Vec<TaskItem>>,
    /// Whether the task-list panel is open (#295 gap 4).
    task_list_open: Mutex<bool>,
    /// Sub-agent activity rows for the pinned tree (#319), in start order.
    agent_rows: Mutex<Vec<AgentRow>>,
    /// Each active agent's own captured transcript (#387), keyed by spawn id. Kept beside the rows
    /// so the cycle view can render the selected agent from the same identity the tree uses. An
    /// agent that finishes stays here until the next user turn (its row does the same); a vanished
    /// id simply falls back to main.
    agent_transcripts: Mutex<BTreeMap<String, AgentTranscript>>,
    /// Which conversation the transcript pane shows (#387): main or one agent, by spawn id.
    view: Mutex<View>,
    /// Main's scroll/follow state while an agent view is open (#387) — saved on entry and restored
    /// on return, so switching never moves where the operator was reading.
    main_state: Mutex<ViewState>,
    /// The permission dialog currently awaiting an answer, if any (#75) — drawn as an overlay.
    pending_dialog: Mutex<Option<PermissionDialog>>,
    /// Scripted answers for [`Ui::request_permission`], drained in order (#75/#77). The live key
    /// capture that fills this from a real keypress lands with the interactive runner; until then
    /// a renderer can be driven deterministically by queueing decisions here (as the tests do).
    scripted_decisions: Mutex<VecDeque<PermissionDecision>>,
    /// Scripted answers for [`TuiUi::ask_workspace_trust`] (#202), drained in order — the chosen
    /// option **index**. Empty (or shorter than asked) means **no answer ⇒ fail closed**: the
    /// caller must treat `None` as "do not trust".
    scripted_trust: Mutex<VecDeque<usize>>,
    /// Queued [`InputEvent`]s for [`Ui::next_input`] (#77). Empty in a non-interactive run.
    input_queue: Mutex<VecDeque<InputEvent>>,
    /// The `❯` cursor position on the open permission dialog (1-based); #77 moves it.
    dialog_selected: Mutex<usize>,
    /// The `/rewind` picker currently awaiting an answer, if any (#232) — drawn as an overlay.
    pending_rewind: Mutex<Option<RewindDialog>>,
    /// Scripted answers for [`Ui::request_rewind`], drained in order (#232). The live key capture
    /// that selects a checkpoint is #77; until then a renderer is driven by queueing choices here.
    scripted_rewinds: Mutex<VecDeque<RewindChoice>>,
    /// The `❯` cursor position on the open rewind picker (1-based); #77 moves it.
    rewind_selected: Mutex<usize>,
    /// The `AskUserQuestion` dialog awaiting an answer, if any (#431) — drawn as an overlay. Its own
    /// slot, per the #247 slot discipline: a question the model asked can never be mistaken for a
    /// permission prompt, a rewind picker, or the mode opt-in.
    pending_question: Mutex<Option<QuestionDialog>>,
    /// The **permissive-mode opt-in** dialog (T-41), if any — drawn as an overlay. It reuses the
    /// [`PermissionDialog`] frame but in its own slot, so an open tool-permission prompt and an open
    /// mode confirmation can never be confused for one another (the #247 slot discipline).
    pending_mode_confirm: Mutex<Option<PermissionDialog>>,
    /// The `❯` cursor position on the open mode-confirm dialog (1-based).
    mode_confirm_selected: Mutex<usize>,
    /// The `/model` picker awaiting an answer, if any (#507) — its own slot, per the #247 slot
    /// discipline: a model choice can never be mistaken for a permission prompt, a rewind picker,
    /// a question, or the mode opt-in.
    pending_model: Mutex<Option<ModelPicker>>,
    /// The `❯` cursor position on the open model picker (1-based).
    model_selected: Mutex<usize>,
    /// The `/takeover session` picker awaiting an answer, if any (#589) — its own slot, per the
    /// #247 slot discipline: a session choice can never be mistaken for a model choice, a
    /// permission prompt, a rewind picker, a question, or the mode opt-in.
    pending_session: Mutex<Option<SessionPicker>>,
    /// The `❯` cursor position on the open session picker, 1-based over the **visible** rows.
    session_selected: Mutex<usize>,
    /// The open `/agents`-family overlay menu (#847) — its own slot, per the #247 slot discipline:
    /// a listings menu can never be mistaken for a permission prompt, a picker or a question.
    ///
    /// Unlike the pickers this one is multi-tab and return-on-confirm: Enter reaches the DRIVER
    /// through [`crate::MenuAction`], so the menu itself resolves to nothing.
    pending_menu: Mutex<Option<crate::asset_menu::AssetMenu>>,
    /// The per-tab row counts the menu header summarises. Held here rather than read off the menu
    /// because the menu carries only its OPEN tab — the other three would count as zero.
    menu_counts: Mutex<Vec<(crate::asset_menu::Tab, usize)>>,
    /// The composer line (the text after `❯ ` on the input row). The interactive key reader
    /// pushes each edit here via [`TuiUi::set_composer`] so the user sees what they type (#132).
    composer: Mutex<String>,
    /// #513: whether the key reader is live. `false` from [`TuiUi::new_starting`] until the
    /// interactive launch spawns its reader, so a composer that cannot yet accept keys paints
    /// inert (muted prompt, a `starting…` status hint) instead of looking ready. Defaults to
    /// `true` for [`TuiUi::new`] — the scripted/test seam never has a startup window to show.
    input_live: Mutex<bool>,
    /// The information header (#190): `jack · <model> · ~/cwd · branch ✱`. Set once at session
    /// start by the runner ([`TuiUi::set_header`]) — the only code that knows the model and cwd.
    header: Mutex<String>,
    /// The active colour theme (#12, T-02/T-34). The status row resolves every [`Segment`] token
    /// through it ([`TuiUi::set_theme`]) instead of naming a literal colour at the call site.
    /// Defaults to [`Theme::dark`] — the operator's one opinionated default (#190).
    theme: Mutex<Theme>,
    /// #773: which rendition of the startup mark to draw. Resolved once at launch
    /// ([`TuiUi::set_rendition`]) from the terminal's declared colour support, so the render path
    /// itself never reads the environment and a pinned frame stays deterministic.
    rendition: Mutex<crate::splash::Rendition>,
    /// #809: whether the full art may EVER draw (`ui.splash`, default full). Resolved once at launch
    /// and pushed in, so the render path reads no environment.
    splash_mode: Mutex<crate::splash::SplashMode>,
    /// #809: set the moment the session has any transcript at all — a resumed session before its
    /// replay, or the first message of a live one — and never cleared.
    ///
    /// This replaces #770's `splash_owed` gate. That flag asked "has the operator's own turn
    /// landed?", so a resumed session held the whole 28-row picture over its history until the
    /// operator typed. The question is really "does this screen already carry text?", and once it
    /// does the art has to go: it costs the conversation rows for a mark the operator has seen.
    splash_stage: Mutex<crate::splash::SplashStage>,
    /// #809: true for the span of a resumed session's replay. A REPLAYED turn must not escalate
    /// `Compact` to `Gone`: the operator resumed to read history, and the mark they were owed at
    /// launch stays until their own first live turn (`gate147`).
    replay_active: AtomicBool,
    /// #809: `false` from `crossterm_quiet` until [`Self::first_frame`], which is deferred past the
    /// theme resolution. The banner is painted from the theme, and drawing it under the default
    /// palette first is exactly the old-logo-then-new-logo flash.
    frame_live: AtomicBool,
    /// #809: the load animation's frame counter, advanced by [`Self::splash_tick`].
    splash_frame: AtomicU32,
    /// #809: is the splash still animating? True from the first frame until the launch calls
    /// [`Self::splash_loaded`]. While true a 30 fps timer repaints; once false the workmark is
    /// static and the timer is stopped, so an idle session costs no frames for a mark already read.
    splash_animating: AtomicBool,
    /// #758: which zone the DISPLAY clock renders in. Resolved once at launch (`ui.clock`, else
    /// [`ClockZone::Local`]) and pushed in by the runner, so no render path reads the environment
    /// and a pinned frame stays deterministic.
    clock_zone: Mutex<ClockZone>,
    /// #738: the operator's nick on an `irc` transcript line. Resolved once at launch from
    /// `ui.nick`, else the OS username ([`crate::irc::nick`]); the renderer never reads the
    /// environment itself, so a pinned frame stays deterministic. Unused by every other theme.
    nick: Mutex<String>,
    /// #354: the operator's home directory, resolved once at construction so the shell-form
    /// composer prompt can shorten the session cwd to `~` without reading the environment per
    /// frame.
    home: Option<PathBuf>,
    /// #354: the machine hostname for the shell-form composer prompt (`user〄host:~/path$ `).
    /// Resolved once at construction, like [`Self::home`].
    hostname: String,
    /// #738: the session's own label for the `irc` status bar — `<name>·<short id>`, else the
    /// short id alone. Pushed by the runner, which is the only code that knows the plan id.
    session_label: Mutex<String>,
    /// #737: which session this window is, in the shape the HEADER wants --
    /// `<name> · <short id>`. Separate from [`Self::session_label`] because the `irc` bar packs
    /// its field without spaces (`[<name>·<short id>]`), which is #738's observed form. Empty
    /// until the runner resolves a name, so a renderer with no session draws no segment.
    session_display: Mutex<String>,
    /// #738: the model id the `irc` status bar names in its `[<model short>]` field. The header
    /// carries it inside a composed string; the bar needs just the id, so it is pushed separately
    /// rather than parsed back out.
    model: Mutex<String>,
    /// #738: the last model **latency** the bar's `[Lag N]` field reports. Held across turns, so an
    /// idle bar still names the last real measurement instead of blanking it the moment a turn
    /// ends; `None` until a turn reports one, because a fabricated `0.0` would claim a measurement
    /// that never happened.
    last_lag_ms: Mutex<Option<u64>>,
    /// Parsed-Markdown blocks keyed by source string (**T-29**), kept across the re-renders of
    /// an in-flight message so a delta re-lexes only the block that changed. Emptied by
    /// [`TuiUi::set_theme`] because fenced-code lines carry resolved theme colours.
    markdown_cache: Mutex<MarkdownCache>,
    /// The slash-command completion menu (#213, T-52/53): the fuzzy matches for the composer's
    /// current `/word`, and the selected row. Empty when the dropdown is closed — composer is not a
    /// slash word, or the user dismissed it.
    slash_matches: Mutex<Vec<String>>,
    /// Selected row in the completion dropdown.
    slash_sel: Mutex<usize>,
    /// First row the completion dropdown draws (#253) — the viewport offset, so a selection past
    /// the last visible row scrolls the list instead of walking off screen.
    slash_off: Mutex<usize>,
    /// How many rows the dropdown painted last frame (#253), so a page jump moves exactly one
    /// screenful of the list rather than a fixed guess at it.
    slash_menu_page: Mutex<usize>,
    /// Session-supplied slash commands (#535): the `--plugin-dir` roots' `commands/*.md`, in
    /// dispatch order, set once by the runner ([`TuiUi::set_plugin_commands`]). Merged with the
    /// static registry by [`crate::slash_menu::matches_with`], so the menu offers exactly what the
    /// session can dispatch and the two sets cannot drift. Each carries the frontmatter description
    /// and argument-hint the menu shows (#350).
    slash_plugin_commands: Mutex<Vec<crate::slash_menu::LoadedCommand>>,
    /// The session working directory (#213, T-54), against which an `@`/path-like completion token
    /// is resolved. Set once by the runner ([`TuiUi::set_cwd`]); the default is `.`.
    cwd: Mutex<PathBuf>,
    /// Buffered assistant text for the current message (#189). Re-rendered into the transcript as
    /// each delta arrives ([`TuiUi::rerender_assistant`]) so plain text shows immediately and
    /// markdown structure (a pipe table) resolves as soon as it is recognisable — text is never
    /// withheld until the message ends. Buffering the whole message and rendering only at
    /// `AssistantTextDone` held back plain text and left a completed turn blank (gate7/gate8).
    assistant_buf: Mutex<String>,
    /// The transcript length at which the current assistant message's rendering begins. A re-render
    /// truncates back to here and re-emits, so the message is drawn exactly once and updated in
    /// place as more text arrives.
    assistant_start: Mutex<usize>,
    /// #515 gap 1: the `(start, end)` transcript rows of the assistant block this turn last
    /// **sealed**, while that block is still a DRAFT the language guard may reject. Set only by
    /// [`TuiUi::seal_assistant_block`]; cleared by every other seal (a notice, an error, a user
    /// turn, a tool row), because those rows are not a draft of anything the guard can reject.
    /// Read and consumed by [`TuiUi::seal_discarded_draft`].
    draft_span: Mutex<Option<(usize, usize)>>,
    /// Buffered reasoning text for the current thinking block (**T-24**). Re-rendered in place as
    /// each delta arrives, exactly like [`TuiUi::assistant_buf`] — but drawn dimmed and, when the
    /// user collapsed it, as one summary row. Empty means no live block.
    thinking_buf: Mutex<String>,
    /// The transcript length at which the live thinking block begins.
    thinking_start: Mutex<usize>,
    /// Transcript rows the live thinking block currently occupies (1 when collapsed).
    thinking_len: Mutex<usize>,
    /// Committed thinking blocks, in transcript order, so `Ctrl-R` can rewrite a finished block
    /// (expand it after the fact) rather than only the one still streaming.
    thinking_blocks: Mutex<Vec<ThinkingBlock>>,
    /// Whether thinking is drawn collapsed (a one-line summary) rather than expanded. Flipped by
    /// `Ctrl-R` (`ComposerKey::ToggleThinking`); the same preference applies to blocks committed
    /// later in the session.
    thinking_collapsed: Mutex<bool>,
    /// #685: the notice row a run of repeats is currently rewriting.
    notice_group: Mutex<Option<NoticeGroup>>,
    /// #891: `seq` -> (row, the text this pane wrote there) for every still-PENDING queued
    /// prompt. Held so the row can be rewritten in place when the model receives it, or marked
    /// when the queue is dropped. The stored text is the guard: a block collapse can shift a row,
    /// and rewriting a stranger's row would be worse than a duplicate.
    queued_rows: Mutex<std::collections::BTreeMap<u64, QueuedRow>>,
    /// #685: each notice row's full unredacted text, for the full-detail view.
    notice_blocks: Mutex<Vec<NoticeBlock>>,
    /// Where the transcript view sits as an **absolute** wrapped-row offset from the top of the
    /// content (#343): `None` follows the live tail. Absolute, not a distance from the tail, so
    /// output arriving while the user reads or selects cannot shift the frame underneath them.
    scroll_offset: Mutex<Option<usize>>,
    /// Output arrived while the view was pinned (#343) — what raises the jump-to-live pill.
    unseen: Mutex<bool>,
    /// `transcript_version` seen on the last prompt-screen frame, so [`TuiUi::draw`] can tell that
    /// new output arrived while the view was pinned.
    seen_version: Mutex<u64>,
    /// Total wrapped rows and viewport height from the last frame — the tail a scroll from the
    /// live view starts at.
    last_total_rows: Mutex<usize>,
    last_view_rows: Mutex<u16>,
    /// Terminal row → spawn id for each agent row drawn in the pinned activity pane (#387), so a
    /// click can open the agent under the pointer. Rebuilt on every frame, like `selection_view`.
    agent_hit_rows: Mutex<Vec<(u16, String)>>,
    /// The cell the `run:` chip occupied on the last frame, so a click on it opens the
    /// background-task panel (#913). `None` when no chip was drawn — an idle session, or one whose
    /// chip the `…` fit shed. Rebuilt on every frame, so a stale rect can never swallow a click the
    /// bar has since moved off.
    background_chip_rect: Mutex<Option<Rect>>,
    /// The in-progress or last mouse selection (#343).
    selection: Mutex<Option<Selection>>,
    /// The transcript pane as last drawn: the map a mouse cell is resolved through (#343).
    selection_view: Mutex<Option<SelectionView>>,
    /// The `copied N chars` footer hint and when it was set (#343) — dropped once stale.
    copy_hint: Mutex<Option<(String, Instant)>>,
    /// #771: how many lines the bottom bar draws — `1` (the default) or `2`. Resolved once at
    /// launch from `ui.status_lines`; `1` must stay byte-identical to the footer without it.
    status_lines: Mutex<u8>,
    /// #771: the tip ids already shown to this operator, loaded from the store at launch and
    /// extended as each one is drawn. A tip leads off the list with [`status::next_tip`] and the
    /// ledger is written back by the runner, so a tip is shown once across sessions, not per frame.
    tips_shown: Mutex<Vec<String>>,
    /// #771: the tip currently on the second line — `(id, text, frames left)`. It is cleared (and
    /// its id moved into [`Self::tips_shown`]) when the hold expires, so a tip is shown **once**
    /// for a readable window rather than once per repaint.
    tip_slot: Mutex<Option<(&'static str, &'static str, u8)>>,
    /// #771: notices that ride the second line. Separate from the transcript notice rows (#685):
    /// these are the ones a two-line bar is allowed to show, and the list is drawn here until it
    /// grows past what the line can hold.
    notices: Mutex<Vec<String>>,
    /// The composer caret's column within the composer text (0-based), moved by a click (#200).
    composer_cursor: Mutex<u16>,
    /// The composer's permission-mode indicator (**T-40**): the label of the mode currently in
    /// force, drawn on the composer row. Set by the interactive key reader when `shift+tab`
    /// cycles the mode ([`TuiUi::set_permission_mode`]); defaults to the default mode's own
    /// label, so the chrome names a real mode before the runner paints it (#295 U4).
    perm_mode: Mutex<String>,
    /// The full-screen transcript scrollback view (**T-44**). When `true`, [`TuiUi::draw`] renders
    /// the transcript alone, filling the frame, instead of the prompt screen (header / transcript
    /// pane / composer / status row) — so a long history can be read back without the prompt in the
    /// way. Toggled by the interactive key reader on `Ctrl-O`
    /// ([`TuiUi::toggle_transcript_screen`]); the same [`TuiUi::scroll_offset`] drives both
    /// screens, so PgUp/PgDn keep scrolling here. Defaults to `false` (the prompt screen).
    transcript_screen: Mutex<bool>,
    /// The live key → action table (**T-49**): the pinned defaults merged with any user
    /// `keybindings` overrides. The open dialogs resolve keys through it, and the idle status
    /// row's hints are derived from it, so a rebound key never advertises the old binding
    /// (the T-50 invariant). Set once at session start by the runner ([`TuiUi::set_keymap`]).
    keymap: Mutex<crate::keymap::Keymap>,
    /// #442: the shared writer whose flush can be deferred, when the backend is the real terminal.
    /// [`Terminal::clear`] emits `ESC[2J` through `execute!`, which FLUSHES on its own, so the pty
    /// receives a blank screen and then — once the frame has been composed — the repaint. A reader
    /// can observe the blank in between and read "nothing is drawn" as a settled state. `begin`
    /// holds the writer's bytes back so `clear` + `draw` leave in ONE flush; `commit` releases them.
    /// `None` for in-memory backends (they never receive a stray write), which keep `clear`'s own
    /// flush — [`TuiUi::new`] defaults to it and [`TuiUi::crossterm`] installs the deferred writer.
    idle_erase: Option<SharedWriter>,
    /// #472: whether running children draw their raw tool-call lines under the compact row.
    ///
    /// `false` by default, and that default is the fix: a busy child emits a tool call several
    /// times a second, and drawing two full-width raw command lines per call made the whole pane
    /// flap — the row's own clock and count moved too, but the long changing command text is what
    /// the eye actually tracked. Collapsed, a child's row changes only in its spinner and its
    /// second-resolution clock, so a redraw is not a distraction. Toggled by
    /// [`ComposerKey::ToggleAgentDetail`] (`Ctrl-P` by default, read from the live keymap).
    agents_expanded: Mutex<bool>,
    /// #472: set when the next frame is a CHILD-UPDATE frame, so `draw` keeps the diff.
    ///
    /// The idle erase (#440) exists so a write from outside the renderer cannot outlive a frame,
    /// but it costs a full-surface clear plus a full repaint. An idle lead receives child events
    /// several times a second for as long as its children run — and it is idle the whole time, so
    /// every one of those took the erase path. That is the issue's "one read came back completely
    /// empty": a reader sampling the tty can catch the clear before the repaint lands. A frame
    /// painted FOR a child update has nothing to erase that the previous frame did not already
    /// erase, so it draws a plain diff.
    ///
    /// #440 (reopened): "nothing to erase" is true of the PREVIOUS frame's content, not of the
    /// screen. A stray write still corrupts cells the diff believes are right, and an idle lead is
    /// idle for the whole life of its children — so with this flag alone nothing repainted those
    /// cells for the entire run, which is exactly the state the issue observed ("stayed through
    /// several turns, across a child agent's run"). The erase is therefore CAPPED BY A CADENCE
    /// rather than dropped: see [`TuiUi::last_erase`].
    child_frame: Mutex<bool>,
    /// #440: when the surface was last fully erased, so a child-update frame can erase OCCASIONALLY
    /// instead of never.
    ///
    /// #472 dropped the erase on every child frame because it ran several times a second and read
    /// as flapping; dropping it entirely left a stray write with nothing to clear it while a child
    /// ran. The compromise is a cadence: consecutive child frames keep the diff, and one at least
    /// [`TuiUi::ERASE_CADENCE`] after the last erase still takes the full clear. A stray fragment
    /// then cannot outlive that bound even on a busy child, while clears stay rare enough
    /// (≤1/s) that the pane does not flap.
    ///
    /// `None` means "nothing has been erased yet", which also covers the first frame after
    /// construction — that one erases as it always did, since there is no established cadence for
    /// it to be inside.
    last_erase: Mutex<Option<Instant>>,
    /// #472: idle erases this renderer has emitted, so the frame guard test can prove a child
    /// update never fully clears the surface.
    #[cfg(test)]
    idle_erases: AtomicU64,
}

impl<B: Backend> TuiUi<B> {
    /// #478: how often a **streamed** delta may paint a frame (~60 fps).
    ///
    /// Not a cosmetic choice: a streamed delta costs ~2 ms of main-thread CPU on the measured
    /// fleet host profile, almost all of it text measurement, and `emit` pays it per event. At 500
    /// deltas/s the renderer spent 99% of a core measuring the same conversation over and over.
    /// At this interval a fast stream paints at most 60 frames/s no matter how many deltas arrive,
    /// and every skipped delta is still applied to the state — the next frame shows it.
    pub const STREAM_FRAME_BUDGET: Duration = Duration::from_millis(16);

    /// #440: how long a stray tty write may survive while a CHILD is running.
    ///
    /// #472 stopped erasing on every child-update frame because a busy child emits several a
    /// second and the full clear plus full repaint is what read as flapping. But an idle lead stays
    /// idle for the whole life of its children, so "no erase on a child frame" meant no erase at
    /// ALL for that entire run — and a write that reached the tty from outside the renderer (a tool
    /// that opens `/dev/tty`, a stray `eprintln!`, a split escape) corrupts cells the incremental
    /// diff believes are correct, so nothing repainted them. That is the reported state: the
    /// fragment "stayed through several turns, across a child agent's run".
    ///
    /// So the erase is bounded by time rather than dropped. Consecutive child frames keep the diff
    /// (the flapping fix survives, because clears go from several a second to at most one), and the
    /// first child frame past this interval takes the full clear, so a stray write cannot outlive
    /// about one second even while a child is busy. One second is chosen against the two costs: it
    /// is long enough that the operator reads at most one clear per second, and short enough that a
    /// fragment is gone before it can be read as content.
    pub const ERASE_CADENCE: Duration = Duration::from_secs(1);

    /// A renderer drawing to `backend`, with the composer live from its first frame.
    pub fn new(backend: B) -> Self {
        Self::build(backend, true, true)
    }

    /// #809: paint the first frame and open the render path. Idempotent.
    ///
    /// Until this runs the renderer is attached but blank, which is what lets the launch resolve the
    /// theme first (see [`Self::crossterm_quiet`]). Every `new`/`new_starting` renderer has already
    /// painted, so calling it there is a no-op.
    pub fn first_frame(&self) {
        if self
            .frame_live
            .swap(true, std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        self.draw();
    }

    /// #809: begin the load animation. Called by the real launch, so a scripted renderer keeps a
    /// pinned still frame.
    pub fn splash_start(&self) {
        self.splash_animating.store(true, Ordering::Relaxed);
    }

    /// #809: one animation frame — advance the counter and repaint. A no-op once loaded, which is
    /// what lets the launch keep one timer and never check a flag of its own.
    pub fn splash_tick(&self) {
        if !self.splash_animating.load(Ordering::Relaxed) {
            return;
        }
        self.splash_frame.fetch_add(1, Ordering::Relaxed);
        self.draw();
    }

    /// #809: the session finished loading, so the wordmark is left static. Idempotent.
    ///
    /// The caller stops its timer on this: from here a repaint is owed only when something else
    /// changes, so an idle session with a splash up renders no frames at all.
    pub fn splash_loaded(&self) {
        if self.splash_animating.swap(false, Ordering::Relaxed) {
            self.draw();
        }
    }

    /// #809: is the splash still animating? The launch's timer reads this to stop itself.
    #[must_use]
    pub fn splash_animating(&self) -> bool {
        self.splash_animating.load(Ordering::Relaxed)
    }

    /// #513: a renderer whose composer starts INERT. The interactive launch calls this (via
    /// [`TuiUi::crossterm`]) because it paints its first frame before the key reader exists; until
    /// [`TuiUi::set_input_live`] is called with `true` the frame must not look ready to type into.
    /// A scripted/test renderer uses [`TuiUi::new`], which has no startup window.
    ///
    /// #881: only the frame BETWEEN those two calls is inert. The SAGE/hunch/MCP setup is no
    /// longer inside it — the launch goes live first and does that work behind a usable composer,
    /// so this window is the paint-to-reader gap alone and not the whole load.
    pub fn new_starting(backend: B) -> Self {
        Self::build(backend, false, true)
    }

    fn build(backend: B, input_live: bool, first_frame: bool) -> Self {
        let mut terminal = Terminal::new(backend).expect("terminal init");
        // Erase before the first write (#132): ratatui's first `draw` diffs against a default
        // buffer and skips blank cells, so any content already on the primary screen (the shell
        // prompt) survives — the character-interleaving the operator saw. `clear()` forces a full
        // repaint of every cell, so the frame starts from a known-blank surface.
        let _ = terminal.clear();
        let ui = Self {
            terminal: Mutex::new(terminal),
            transcript: Mutex::new(Vec::new()),
            fold_rows: Mutex::new(Vec::new()),
            snapshot: Mutex::new(None),
            answer_width: Mutex::new(0),
            transcript_version: Mutex::new(0),
            heights_key: Mutex::new((0, 0)),
            line_heights: Mutex::new(Vec::new()),
            heights_valid: Mutex::new((0, 0)),
            status: Mutex::new(String::new()),
            working: Mutex::new(None),
            waiting_for_you: Mutex::new(false),
            turn_started: Mutex::new(None),
            #[cfg(test)]
            elapsed_pin: Mutex::new(None),
            tools_in_flight: Mutex::new(0),
            frame_budget: Mutex::new(None),
            stream_frame_at: Mutex::new(None),
            stream_pending: AtomicBool::new(false),
            render_dirty: AtomicBool::new(false),
            #[cfg(test)]
            frames_painted: AtomicU64::new(0),
            #[cfg(test)]
            renders: AtomicU64::new(0),
            #[cfg(test)]
            heights_measured: AtomicU64::new(0),
            monitors: Mutex::new(0),
            schedules: Mutex::new(0),
            live_notice: Mutex::new(None),
            ambient_notice: Mutex::new(None),
            marquee_frame: AtomicU64::new(0),
            pool_wait: std::sync::Arc::new(crate::PoolWait::default()),
            background_tasks: Mutex::new(0),
            memory_hold: Mutex::new(None),
            memory_health: Mutex::new(None),
            background_rows: Mutex::new(Vec::new()),
            monitor_rows: Mutex::new(Vec::new()),
            chip_anim_since: Mutex::new(None),
            background_list_open: Mutex::new(false),
            background_selected: Mutex::new(0),
            folded_history: Mutex::new(0),
            context_window: Mutex::new(None),
            tool_names: Mutex::new(HashMap::new()),
            tool_cards: Mutex::new(Vec::new()),
            finished_cards: Mutex::new(HashMap::new()),
            tool_runs: Mutex::new(Vec::new()),
            thinking_started: Mutex::new(None),
            focus: Mutex::new(None),
            last_finished_card: Mutex::new(None),
            card_pager: Mutex::new(None),
            card_pager_scroll: Mutex::new(0),
            tasks: Mutex::new(Vec::new()),
            task_list_open: Mutex::new(false),
            agent_rows: Mutex::new(Vec::new()),
            agent_transcripts: Mutex::new(BTreeMap::new()),
            view: Mutex::new(View::Main),
            main_state: Mutex::new(ViewState::default()),
            pending_dialog: Mutex::new(None),
            scripted_decisions: Mutex::new(VecDeque::new()),
            scripted_trust: Mutex::new(VecDeque::new()),
            input_queue: Mutex::new(VecDeque::new()),
            dialog_selected: Mutex::new(1),
            pending_rewind: Mutex::new(None),
            scripted_rewinds: Mutex::new(VecDeque::new()),
            rewind_selected: Mutex::new(1),
            pending_question: Mutex::new(None),
            pending_mode_confirm: Mutex::new(None),
            mode_confirm_selected: Mutex::new(1),
            pending_model: Mutex::new(None),
            model_selected: Mutex::new(1),
            pending_session: Mutex::new(None),
            session_selected: Mutex::new(1),
            pending_menu: Mutex::new(None),
            menu_counts: Mutex::new(Vec::new()),
            composer: Mutex::new(String::new()),
            input_live: Mutex::new(input_live),
            header: Mutex::new(String::new()),
            theme: Mutex::new(Theme::dark()),
            rendition: Mutex::new(crate::splash::Rendition::from_env()),
            splash_mode: Mutex::new(crate::splash::SplashMode::Full),
            splash_stage: Mutex::new(crate::splash::SplashStage::Art),
            replay_active: AtomicBool::new(false),
            frame_live: AtomicBool::new(first_frame),
            // Only the real launch animates (`new`/`new_starting` callers are scripted or tests, and
            // a pinned frame must stay pinned). `crossterm_quiet` turns it on with the frame.
            splash_frame: AtomicU32::new(0),
            splash_animating: AtomicBool::new(false),
            clock_zone: Mutex::new(ClockZone::Local),
            nick: Mutex::new(crate::irc::nick(None, os_username().as_deref())),
            home: os_home(),
            hostname: os_hostname(),
            session_label: Mutex::new(String::new()),
            session_display: Mutex::new(String::new()),
            model: Mutex::new(String::new()),
            last_lag_ms: Mutex::new(None),
            markdown_cache: Mutex::new(MarkdownCache::default()),
            slash_matches: Mutex::new(Vec::new()),
            slash_sel: Mutex::new(0),
            slash_off: Mutex::new(0),
            slash_menu_page: Mutex::new(0),
            slash_plugin_commands: Mutex::new(Vec::new()),
            cwd: Mutex::new(PathBuf::from(".")),
            assistant_buf: Mutex::new(String::new()),
            assistant_start: Mutex::new(0),
            draft_span: Mutex::new(None),
            thinking_buf: Mutex::new(String::new()),
            thinking_start: Mutex::new(0),
            thinking_len: Mutex::new(0),
            thinking_blocks: Mutex::new(Vec::new()),
            thinking_collapsed: Mutex::new(true),
            notice_group: Mutex::new(None),
            queued_rows: Mutex::new(std::collections::BTreeMap::new()),
            notice_blocks: Mutex::new(Vec::new()),
            scroll_offset: Mutex::new(None),
            unseen: Mutex::new(false),
            seen_version: Mutex::new(0),
            last_total_rows: Mutex::new(0),
            last_view_rows: Mutex::new(0),
            agent_hit_rows: Mutex::new(Vec::new()),
            background_chip_rect: Mutex::new(None),
            selection: Mutex::new(None),
            selection_view: Mutex::new(None),
            copy_hint: Mutex::new(None),
            status_lines: Mutex::new(1),
            tips_shown: Mutex::new(Vec::new()),
            tip_slot: Mutex::new(None),
            notices: Mutex::new(Vec::new()),
            composer_cursor: Mutex::new(0),
            perm_mode: Mutex::new(crate::keymap::PermMode::Default.label().to_string()),
            transcript_screen: Mutex::new(false),
            keymap: Mutex::new(crate::keymap::Keymap::defaults()),
            idle_erase: None,
            agents_expanded: Mutex::new(false),
            child_frame: Mutex::new(false),
            last_erase: Mutex::new(None),
            #[cfg(test)]
            idle_erases: AtomicU64::new(0),
        };
        // Paint an initial frame so a freshly-started session is not a blank terminal. A real
        // TUI shows its chrome before the first event; the PTY gate captures this first frame,
        // and without it `jack-screen.txt` was zero bytes. (The first #78 run scored agreement
        // on absence because nothing was ever drawn.)
        ui.draw();
        ui
    }

    /// Replace the composer line and redraw (#132) — the key reader calls this on every edit so
    /// the user sees what they type. Passing an empty string clears the composer (on submit).
    pub fn set_composer(&self, text: impl Into<String>) {
        let text = text.into();
        // Caret at the END of the text. #202 regression from !305: the caret must follow the TEXT —
        // it was written ONLY by the click handler, so it sat at 0 while the text grew past it.
        // Every edit that has no mid-text position (accept, click, the clear on submit) funnels
        // through here; the interactive key reader uses `set_composer_caret` to place it precisely.
        let caret = text.chars().count();
        self.set_composer_caret(text, caret);
    }

    /// Replace the composer line **and its caret column** and redraw (T-10). The interactive key
    /// reader drives this on every edit so the caret lands where the model says — mid-text after a
    /// `Left`/`Home`/word move, so `Backspace` then deletes *at* the caret rather than the tail.
    /// Before the caret model, `set_composer` only ever parked the caret at the text's end.
    /// `caret` is a char index into `text`; the terminal cursor is parked there at draw time.
    pub fn set_composer_caret(&self, text: impl Into<String>, caret: usize) {
        *self.composer_cursor.lock().unwrap() = caret as u16;
        *self.composer.lock().unwrap() = text.into();
        // #213: every composer edit funnels here (typing, backspace, the clear on submit), so the
        // completion dropdown is recomputed from the new text in one place for all of them.
        self.refresh_slash_menu();
        self.draw();
    }

    /// #513: mark whether the key reader is live and repaint. While `false` the composer paints
    /// inert (muted `❯`, a `starting…` status hint) so the operator is told the screen cannot yet
    /// take input; the interactive launch calls `set_input_live(true)` once the reader is spawned.
    pub fn set_input_live(&self, live: bool) {
        *self.input_live.lock().unwrap() = live;
        self.draw();
    }

    /// #513: whether the key reader is live (the last value passed to
    /// [`TuiUi::set_input_live`], or the constructor's choice).
    #[must_use]
    pub fn input_live(&self) -> bool {
        *self.input_live.lock().unwrap()
    }

    /// Set the composer's permission-mode indicator and redraw (**T-40**). The interactive key
    /// reader calls this when `shift+tab` cycles the mode, so the badge always names the mode
    /// actually in force — the key is wired to the engine, not a label with no effect (#145/T-50).
    pub fn set_permission_mode(&self, label: impl Into<String>) {
        *self.perm_mode.lock().unwrap() = label.into();
        self.draw();
    }

    /// The composer's current permission-mode label (**T-40**) — the value drawn in the indicator.
    #[must_use]
    pub fn permission_mode(&self) -> String {
        self.perm_mode.lock().unwrap().clone()
    }

    /// Recompute the completion dropdown from the composer (#213, T-52/53/54): a unified engine
    /// over two sources. A `/word` that matches a real command uses the **slash-command** source;
    /// otherwise the **file-paths** source opens when the trailing token is `@`/path-like. Empty
    /// means the dropdown is closed. Selection resets to the first row.
    fn refresh_slash_menu(&self) {
        let text = self.composer.lock().unwrap().clone();
        let extra = self.slash_plugin_commands.lock().unwrap().clone();
        let extra_names: Vec<String> = extra.iter().map(|c| c.name.clone()).collect();
        let cmds: Vec<String> = crate::slash_menu::matches_with(&text, &extra_names);
        // Commands win where both could apply (a lone `/word`); a real command match is never
        // shadowed by the path source. An absolute path (`/etc/h`) matches no command, so it falls
        // through to the file source.
        let ms = if cmds.is_empty() {
            let cwd = self.cwd.lock().unwrap().clone();
            crate::path_complete::path_matches(&text, &cwd)
        } else {
            cmds
        };
        *self.slash_matches.lock().unwrap() = ms;
        // #253: a filter re-ranks the list, so an offset from the old ranking would hide the first
        // match — the scroll resets with the selection.
        *self.slash_sel.lock().unwrap() = 0;
        *self.slash_off.lock().unwrap() = 0;
    }

    /// Register the session's `--plugin-dir` slash commands (#535), as typed (`/jack-dev:claim`).
    ///
    /// Called once at session start by the interactive runner, from the SAME parse the dispatcher
    /// resolves against — so a plugin command the menu offers is always one the session can
    /// dispatch, and the offered and dispatchable sets are equal by construction (#512).
    pub fn set_plugin_commands(&self, commands: Vec<crate::slash_menu::LoadedCommand>) {
        // Refreshes (#922): the runner registers these AFTER the first frame is painted (#839),
        // while the key reader is already live — so a `/` typed into that startup window was
        // matched against an EMPTY set and offered nothing until the next keystroke, which is what
        // made gate91 fail on a plain checkout while a paced CI run passed. With an empty composer
        // the refresh is cheap: the `@`/path source is skipped until the text is path-like, and
        // with no text the dropdown stays closed.
        *self.slash_plugin_commands.lock().unwrap() = commands;
        self.refresh_slash_menu();
    }

    /// Move the completion selection by `delta`, clamped (#213, T-53). No-op when closed.
    pub fn slash_select(&self, delta: i32) {
        let n = self.slash_matches.lock().unwrap().len();
        if n == 0 {
            return;
        }
        let mut sel = self.slash_sel.lock().unwrap();
        *sel = (*sel as i32 + delta).clamp(0, n as i32 - 1) as usize;
        drop(sel);
        self.draw();
    }

    /// Jump the completion selection to an absolute row, clamped (#253). No-op when closed.
    ///
    /// The jump keys drive this: `First` is row 0, `Last` is the end, and the page keys step by a
    /// screenful. The window follows on the next frame, so a jump always lands on a visible row.
    pub fn slash_select_to(&self, row: usize) {
        let n = self.slash_matches.lock().unwrap().len();
        if n == 0 {
            return;
        }
        *self.slash_sel.lock().unwrap() = row.min(n - 1);
        self.draw();
    }

    /// Move the selection one screenful, in the dropdown's own row units (#253).
    ///
    /// The page size is the visible band, so PgDn moves exactly what the operator can see — the
    /// clamp still applies at both ends, where `slash_select` handles it.
    pub fn slash_select_page(&self, dir: i32, page: usize) {
        let n = self.slash_matches.lock().unwrap().len();
        if n == 0 {
            return;
        }
        let sel = *self.slash_sel.lock().unwrap();
        let step = (page.max(1) as i32) * dir;
        *self.slash_sel.lock().unwrap() = (sel as i32 + step).clamp(0, n as i32 - 1) as usize;
        self.draw();
    }

    /// The dropdown's page size in rows (#253) — what PgUp/PgDn move by.
    ///
    /// Read back from the last painted menu height so a page is exactly what the operator can see.
    /// Before the first frame there is no measurement, so the conventional 10 is used.
    pub fn slash_menu_page(&self) -> usize {
        let h = *self.slash_menu_page.lock().unwrap();
        if h == 0 {
            10
        } else {
            h
        }
    }

    /// Accept the selected completion (#213, T-52/53/54): replaces the composer's **trailing token**
    /// with it and closes the menu. Uniform across sources — a command replaces the whole buffer
    /// (`/q` → `/quit`), a path replaces only the trailing token (`see @src/m` → `see @src/main.rs`).
    /// `None` when the menu is closed — nothing to accept — so a caller can fall through to submit.
    pub fn slash_accept(&self) -> Option<String> {
        let ms = self.slash_matches.lock().unwrap().clone();
        if ms.is_empty() {
            return None;
        }
        let sel = (*self.slash_sel.lock().unwrap()).min(ms.len() - 1);
        let chosen = ms[sel].clone();
        let text = self.composer.lock().unwrap().clone();
        let new_text = replace_trailing_token(&text, &chosen);
        *self.composer.lock().unwrap() = new_text.clone();
        *self.composer_cursor.lock().unwrap() = new_text.chars().count() as u16;
        self.refresh_slash_menu();
        self.draw();
        Some(new_text)
    }

    /// Tab: extend the composer to the unambiguous completion of the current source (#213, T-54).
    /// The sole candidate, or the longest common prefix of several — but only when that lengthens
    /// the current token (otherwise Tab is a no-op and the dropdown disambiguates). A directory
    /// entry carries a trailing `/`, so completing it moves the token **into** the directory. `None`
    /// means "leave the composer alone".
    pub fn slash_complete(&self) -> Option<String> {
        let ms = self.slash_matches.lock().unwrap().clone();
        if ms.is_empty() {
            return None;
        }
        let text = self.composer.lock().unwrap().clone();
        let token = trailing_token(&text);
        // Tab EXTENDS the token, so prefer the candidates the token is an actual prefix of; a
        // fuzzy-but-not-prefix match must not block a real completion. This keeps `/q` → `/quit`
        // now that `/review-queue` contains a `q` (#519). When no candidate shares the prefix
        // (e.g. a path source), the full match set behaves exactly as before.
        let prefixed: Vec<String> = ms
            .iter()
            .filter(|candidate| candidate.starts_with(token))
            .cloned()
            .collect();
        let ms = if prefixed.is_empty() { ms } else { prefixed };
        let repl = match ms.as_slice() {
            [only] => only.clone(),
            many => {
                let lcp = longest_common_prefix(many)?;
                if lcp.len() <= token.len() {
                    return None;
                }
                lcp
            }
        };
        let new_text = replace_trailing_token(&text, &repl);
        if new_text == text {
            return None;
        }
        *self.composer.lock().unwrap() = new_text.clone();
        *self.composer_cursor.lock().unwrap() = new_text.chars().count() as u16;
        self.refresh_slash_menu();
        self.draw();
        Some(new_text)
    }

    /// The session working directory (#213, T-54), against which an `@`/path-like token resolves.
    /// The runner sets it once at session start; the renderer cannot know the cwd itself.
    pub fn set_cwd(&self, cwd: impl Into<PathBuf>) {
        *self.cwd.lock().unwrap() = cwd.into();
        self.refresh_slash_menu();
        self.draw();
    }

    /// Close the completion dropdown without changing the composer (#213, Esc).
    pub fn slash_dismiss(&self) {
        self.slash_matches.lock().unwrap().clear();
        self.draw();
    }

    /// The open completion matches (#213) — so a gate can assert the dropdown contents.
    pub fn slash_menu_matches(&self) -> Vec<String> {
        self.slash_matches.lock().unwrap().clone()
    }

    /// The composer caret's column within the composer text (#202). The rendered cursor sits this
    /// many cells past `❯ `, so a gate can assert it tracks what is typed (the defect: it stayed 0
    /// while the text grew, because only the click handler ever wrote it).
    pub fn composer_cursor_col(&self) -> u16 {
        *self.composer_cursor.lock().unwrap()
    }

    /// The cells a composer row has for text at `frame_width` (#836): the frame less the prompt
    /// lead, which only the FIRST row spends on `❯ ` and every later row spends on an indent of
    /// the same width, so one width serves all of them.
    ///
    /// The draw, the wrapped-height measure and the caret park all ask here, so none of them can
    /// wrap at a column another one does not — a mismatch would reserve the wrong row count or
    /// park the cursor on a row the text never reached.
    fn composer_inner_width(&self, frame_width: u16, theme: &Theme) -> u16 {
        let nick = self.nick.lock().unwrap();
        frame_width
            .saturating_sub(composer_lead_width(theme, &nick))
            .max(1)
    }

    /// #354: the shell-form prompt lead for this session — `user〄host:~/cwd$ ` (or `@` under a
    /// 16-colour/mono rendition), with its measured display width. The draw, the click hit test
    /// and the transcript echo all ask here, so the painted glyphs and the cursor column agree.
    fn shell_prompt(&self, theme: &Theme) -> (Vec<Span<'static>>, u16) {
        let user = self.nick.lock().unwrap().clone();
        let cwd = self.cwd.lock().unwrap().clone();
        let rendition = *self.rendition.lock().unwrap();
        shell_prompt_spans(
            &user,
            &self.hostname,
            &cwd,
            self.home.as_deref(),
            rendition,
            theme,
        )
    }

    /// The information header text (#190). The runner sets it once, since the renderer cannot know
    /// the model, the cwd or the git branch. Empty → no header row is drawn.
    pub fn set_header(&self, header: impl Into<String>) {
        *self.header.lock().unwrap() = header.into();
        self.draw();
    }

    /// Swap the active colour theme (#12, T-02) and redraw. The status row resolves every segment
    /// token through it, so changing the theme re-hues the row without touching a call site.
    pub fn set_theme(&self, theme: Theme) {
        *self.theme.lock().unwrap() = theme;
        // T-29: a fenced-code line's spans hold **resolved** colours, so cached blocks are stale
        // against the new theme; drop them rather than draw the old palette.
        self.markdown_cache.lock().unwrap().clear();
        self.draw();
    }

    /// #773: choose the splash rendition to draw, overriding the one resolved at construction.
    ///
    /// The render path never reads the environment, so this is the only seam that may pick a
    /// rendition. Redraws because the choice changes the art's colours.
    pub fn set_rendition(&self, rendition: crate::splash::Rendition) {
        *self.rendition.lock().unwrap() = rendition;
        self.draw();
    }

    /// #809: the session already has text, so the art gives way to the one-row mark.
    ///
    /// Idempotent and one-way. The launch calls it BEFORE the replay when it is resuming a session
    /// with history, so the very first frame is already collapsed and no 28-row picture covers the
    /// transcript the operator resumed for; the replay's own turns then keep it collapsed.
    pub fn begin_replay(&self) {
        self.replay_active
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let mut stage = self.splash_stage.lock().unwrap();
        if *stage == crate::splash::SplashStage::Art {
            *stage = crate::splash::SplashStage::Compact;
        }
        drop(stage);
        self.draw();
    }

    /// #809: a replay finished. Only the replay marker clears, so the one-row mark the resume was
    /// given survives until the operator's own turn takes it down.
    pub fn end_replay(&self) {
        self.replay_active
            .store(false, std::sync::atomic::Ordering::Relaxed);
        self.draw();
    }

    /// #809: collapse the art now that the transcript carries a message.
    ///
    /// Called from the `UserTurn` arm, so a LIVE session collapses at exactly the same moment a
    /// resumed one does: on its first message, never at a later operator turn.
    fn yield_splash(&self) {
        // A replayed turn is the transcript being restored, not the operator typing, so it leaves
        // the mark alone; only a live turn takes it the rest of the way down.
        if self
            .replay_active
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let mut stage = self.splash_stage.lock().unwrap();
        if *stage != crate::splash::SplashStage::Gone {
            *stage = crate::splash::SplashStage::Gone;
            // Drawn from the arm's normal repaint, not here: this holds the lock.
        }
    }

    /// #809: `ui.splash` — whether the full art may draw at all.
    pub fn set_splash_mode(&self, mode: crate::splash::SplashMode) {
        *self.splash_mode.lock().unwrap() = mode;
        self.draw();
    }

    /// #809: the active `ui.splash` value, so the launch can decide whether an animation is worth
    /// starting without reaching into the renderer's locks.
    #[must_use]
    pub fn splash_mode(&self) -> crate::splash::SplashMode {
        *self.splash_mode.lock().unwrap()
    }

    /// #773: the active rendition, so the launch can tell a colour terminal (which may animate) from
    /// the mono fallback (which may not — a moving picture in no colour reads as flicker).
    #[must_use]
    pub fn rendition(&self) -> crate::splash::Rendition {
        *self.rendition.lock().unwrap()
    }

    /// #758: choose the zone the display clock renders in (`ui.clock`, else local).
    ///
    /// Set at launch by the runner, exactly like the theme. The guard is released before `draw()`
    /// runs, so this never holds two locks at once.
    pub fn set_clock_zone(&self, zone: ClockZone) {
        *self.clock_zone.lock().unwrap() = zone;
        self.draw();
    }

    /// #738: set the operator's nick for the opt-in `irc` theme. A no-op on every other theme —
    /// nothing else draws a nick — so a caller can set it unconditionally at launch.
    pub fn set_nick(&self, nick: impl Into<String>) {
        *self.nick.lock().unwrap() = nick.into();
        self.draw();
    }

    /// #771: how many lines the bottom bar draws (`ui.status_lines`). `1` is the default and
    /// leaves every frame byte-identical; `2` adds the context line under the identity line.
    ///
    /// Set once at launch, like the theme. Also switches the keymap's context hints on or off so
    /// the bar never derives a hint line it will not draw.
    pub fn set_status_lines(&self, lines: u8) {
        *self.status_lines.lock().unwrap() = lines;
        self.keymap.lock().unwrap().set_context_hints(lines >= 2);
        self.draw();
    }

    /// #771: the lines the bottom bar draws (clamped to `1..=2`), so the launcher and a test can
    /// observe the resolved value.
    #[must_use]
    pub fn status_lines(&self) -> u8 {
        (*self.status_lines.lock().unwrap()).clamp(1, 2)
    }

    /// #771: seed the tips already shown, from the operator's store. A tip whose id is in here is
    /// never drawn again.
    pub fn set_tips_shown(&self, shown: Vec<String>) {
        *self.tips_shown.lock().unwrap() = shown;
        *self.tip_slot.lock().unwrap() = None;
        self.draw();
    }

    /// #771: the tip ids shown so far — what the runner persists after a frame drew one.
    ///
    /// Reads the settled ledger plus a tip that is still on screen, so the runner picks up an id
    /// without having to wait out the hold.
    #[must_use]
    pub fn tips_shown(&self) -> Vec<String> {
        let mut shown = self.tips_shown.lock().unwrap().clone();
        if let Some((id, _, _)) = *self.tip_slot.lock().unwrap() {
            if !shown.iter().any(|seen| seen == id) {
                shown.push(id.to_string());
            }
        }
        shown
    }

    /// #771: replace the notices the second line carries. Drawn newest-last; the first line never
    /// sees them, so a single-line session is untouched.
    pub fn set_notices(&self, notices: Vec<String>) {
        *self.notices.lock().unwrap() = notices;
        self.draw();
    }

    /// #771: append one short notice to the second line's tail, keeping the newest
    /// [`BAR_NOTICE_CAP`] and dropping an exact repeat of the one already at the tail so a source
    /// that re-reports does not stack identical copies. A no-op on a one-line bar, where nothing
    /// draws the list.
    ///
    /// Takes the already-shortened text ([`crate::notice::shorten`]) the caller computed, so the
    /// bar and the transcript row show the same redaction.
    fn record_bar_notice(&self, short: &str) {
        if self.status_lines() < 2 {
            return;
        }
        let mut notices = self.notices.lock().unwrap();
        if notices.last().is_some_and(|last| last == short) {
            return;
        }
        notices.push(short.to_string());
        let over = notices.len().saturating_sub(Self::BAR_NOTICE_CAP);
        if over > 0 {
            notices.drain(..over);
        }
    }

    /// #738: set the `irc` status bar's session label (`<name>·<short id>`, or the id alone).
    /// The runner supplies it because only the runner holds the session plan.
    pub fn set_session_label(&self, label: impl Into<String>) {
        *self.session_label.lock().unwrap() = label.into();
        self.draw();
    }

    /// #737: set the header's session segment — `<name> · <short id>`. A no-op on `irc`, whose
    /// status bar already carries the same fact in its own shape, so a caller may set both
    /// unconditionally and neither theme prints it twice.
    pub fn set_session_display(&self, display: impl Into<String>) {
        *self.session_display.lock().unwrap() = display.into();
        self.draw();
    }

    /// Install the session's resolved key table — the pinned defaults with the user's
    /// `keybindings` merged over them (**T-49**) — and redraw so the idle hint row follows.
    pub fn set_keymap(&self, mut keymap: crate::keymap::Keymap) {
        // #771: carry the bar's context switch across a rebind. `set_status_lines` is what turns
        // it on, so a keymap installed afterwards (a `/keys` rebind, a re-resolve at launch) must
        // inherit it or the second line would silently lose its hints.
        keymap.set_context_hints(self.status_lines() >= 2);
        *self.keymap.lock().unwrap() = keymap;
        self.draw();
    }

    /// Push the active turn's live metrics (#12, T-09/T-32) and redraw — or pass `None` when no
    /// turn is in flight, which selects the idle row. Called by the runner's turn loop, which is
    /// the only code that knows the turn id and the token count.
    ///
    /// The **token** fields (`output_tokens`, `time_to_first_token_ms`) come from here; the
    /// **elapsed** column is the renderer's own — it holds the wall-clock start and refreshes
    /// `elapsed_ms` on every redraw, so both the elapsed cell and the derived `tok/s` are computed
    /// from one clock and cannot disagree. A caller may leave `elapsed_ms` at 0.
    pub fn set_working(&self, working: Option<(u64, TurnMetrics)>) {
        // #738: remember the model's own latency for the `irc` bar. Recorded only when the turn
        // reports one, so the field never invents a number the provider did not give.
        if let Some((_, metrics)) = working {
            if let Some(ms) = metrics.time_to_first_token_ms {
                *self.last_lag_ms.lock().unwrap() = Some(ms);
            }
        }
        *self.working.lock().unwrap() = working;
        self.draw();
    }

    /// #437: repaint the live row from its own clock, with no state change.
    ///
    /// The renderer owns no timer by design — a frame is painted on the event that changed it — but
    /// a **foreground command** emits nothing between `ToolCallStarted` and `ToolCallFinished`, so
    /// during the one case the operator most wants a clock (a long build) nothing redrew and the
    /// row read `Thinking… 50m36s` for six minutes. The runner's turn loop calls this on a tick
    /// while a call is in flight, which is the only state that is silent by nature. Two frames are
    /// byte-identical when the elapsed cell has not moved a whole step, so an idle tick costs a
    /// diff and paints nothing.
    ///
    /// #478: this tick is also the flush for a frame the frame budget held back. A streamed delta
    /// skips its paint when it lands inside the budget, but the state it changed still owes the
    /// terminal a frame; without this the streamed text only appeared on the stream's NEXT event,
    /// which on a slow stream is up to seconds away (gate36 waited on `MID`, saw the frame that
    /// preceded it, and read the withheld partial line off the screen). A held frame is by
    /// definition at least one budget overdue when the next tick arrives, and a tick with nothing
    /// owed is still only a diff, so the flush costs no extra painting on an idle screen.
    ///
    /// #472: a held CHILD delta raises the same flag, so a busy child's frame is also paid within
    /// one tick. That is what bounds the panel's latency under the budget, and it is what keeps the
    /// #440 erase cadence reachable while the child stream is coalesced.
    pub fn tick(&self) {
        if self.stream_pending.swap(false, Ordering::Relaxed) {
            // The frame this paints carries the held delta, so it starts the next budget interval.
            *self.stream_frame_at.lock().unwrap() = Some(Instant::now());
        }
        self.draw();
    }

    /// #437: is a tool call executing right now? The runner's turn loop reads this to decide
    /// whether the silent state it is in is the one that owes the clock a redraw — a foreground
    /// command is silent by nature, while a streaming model keeps its own frames coming.
    #[must_use]
    pub fn tool_in_flight(&self) -> bool {
        *self.tools_in_flight.lock().unwrap() > 0
    }

    /// #782: the shared pool-wait cell this renderer draws from, so the turn loop can arm and
    /// clear the wait it is blocked in. Cloned `Arc`, so the loop holds it across the pool call
    /// without borrowing the renderer.
    #[must_use]
    pub fn pool_wait_handle(&self) -> std::sync::Arc<crate::PoolWait> {
        self.pool_wait.clone()
    }

    /// #782: is the main thread blocked on a pool round right now? The pool emits nothing while it
    /// runs, so a loop that gates its repaint on activity must tick on this too or the row sits
    /// frozen for the whole round. The turn loop's repaint is unconditional since #783 and no longer
    /// needs to ask; this stays the predicate for a caller that still gates.
    #[must_use]
    pub fn pool_waiting(&self) -> bool {
        self.pool_wait.snapshot().is_some()
    }

    /// #478: a streamed delta changed state but the budget held its frame, so a frame is owed to
    /// the driver's next [`TuiUi::tick`]. That flush is what keeps the budget from delaying a
    /// streamed line past the next event, which is the bug the pty gate caught.
    #[must_use]
    pub fn stream_frame_pending(&self) -> bool {
        self.stream_pending.load(Ordering::Relaxed)
    }

    /// #133: is anything the chip animates running — a background shell or a live sub-agent?
    ///
    /// The idle loop asks this to decide whether it owes a fast tick. A waiting monitor is
    /// deliberately not counted: a watch can live for hours, and a chip that never stops moving says
    /// nothing about whether anything is happening. Read from the same two lists the chip counts, so
    /// the predicate and the drawn chip cannot disagree.
    #[must_use]
    pub fn chip_animating(&self) -> bool {
        self.background_rows
            .lock()
            .unwrap()
            .iter()
            .any(|row| row.kind == crate::KIND_SHELL)
            || self
                .agent_rows
                .lock()
                .unwrap()
                .iter()
                .any(|a| a.finished.is_none() && !a.settled)
    }

    /// #478: set how often a *streamed* delta may paint a frame; `None` paints every event.
    pub fn set_frame_budget(&self, budget: Option<Duration>) {
        *self.frame_budget.lock().unwrap() = budget;
    }

    /// #478: frames actually painted, for the budget guard test.
    #[cfg(test)]
    fn frames_painted(&self) -> u64 {
        self.frames_painted.load(Ordering::Relaxed)
    }

    /// #478: assistant re-renders performed, for the render-work guard test. The budget test above
    /// bounds the PAINT; this bounds the WORK that the paint used to drag along per event.
    #[cfg(test)]
    fn renders(&self) -> u64 {
        self.renders.load(Ordering::Relaxed)
    }

    /// #478: transcript lines re-wrapped since construction, for the height-cache guard. Bounds the
    /// scaling term the render counter cannot see: how much of the conversation one frame
    /// re-measures.
    #[cfg(test)]
    fn heights_measured(&self) -> u64 {
        self.heights_measured.load(Ordering::Relaxed)
    }

    /// #478: paint the frame an `emit` owes, holding *streamed* deltas to the frame budget.
    ///
    /// The budget drops no event: `emit` has already applied every one to the state, and only the
    /// paint is held. What it must not do is drop the FRAME — a held delta records that a frame is
    /// owed, and [`TuiUi::tick`] paints it on the driver's next tick. The protocol's terminal
    /// events (`AssistantTextDone`, `ThinkingDone`, `ToolCallFinished`, `TurnFinished`) paint
    /// immediately as well, so the stream's last frame never waits for the tick.
    ///
    /// #472: a held CHILD delta follows the same contract, and the flush is what keeps #440's
    /// erase cadence honest on the budgeted path — the tick's `draw` is the frame that runs the
    /// cadence check, so a stray tty write is still cleared within one driver tick (`draw` is not
    /// skipped by the budget; only the frames a burst would have painted are).
    fn paint(&self, streamed: bool) {
        if streamed && self.over_stream_budget() {
            self.stream_pending.store(true, Ordering::Relaxed);
            return;
        }
        // A frame is being painted and it carries every change made since the last one, so any
        // frame an earlier held delta was owed is paid by this paint.
        self.stream_pending.store(false, Ordering::Relaxed);
        #[cfg(test)]
        self.frames_painted.fetch_add(1, Ordering::Relaxed);
        self.draw();
    }

    /// #478: may this streamed delta paint now? `true` when it is too soon after the last one.
    ///
    /// Paints (and records the time) whenever the budget allows, so the caller's next check is
    /// measured from the last frame that actually reached the terminal.
    fn over_stream_budget(&self) -> bool {
        let Some(budget) = *self.frame_budget.lock().unwrap() else {
            return false;
        };
        let mut last = self.stream_frame_at.lock().unwrap();
        if last.is_some_and(|at| at.elapsed() < budget) {
            return true;
        }
        *last = Some(Instant::now());
        false
    }

    /// #472: how many times this renderer has fully erased the surface, for the frame guard.
    ///
    /// The guard test drives a child update through `emit` and asserts the count does not move for
    /// CONSECUTIVE child frames — a child frame must keep the diff, never the full clear that a
    /// reader can catch as a blank (#440 bounds it by a cadence rather than forbidding it).
    #[cfg(test)]
    fn idle_erases(&self) -> u64 {
        self.idle_erases.load(Ordering::Relaxed)
    }

    /// #440: pretend the last erase happened `ago` ago, so the cadence guard is graded without a
    /// real wait.
    ///
    /// The cadence is wall-clock, and a test that slept for it would be both slow and load-flaky;
    /// the guard's subject is the DECISION (erase or not), which this makes exact. Compiled out of
    /// the shipped binary, like [`TuiUi::elapsed_pin`].
    #[cfg(test)]
    fn backdate_last_erase(&self, ago: Duration) {
        *self.last_erase.lock().unwrap() = Instant::now().checked_sub(ago);
    }

    /// Install the model's **context window** in tokens (#431, T2-5) so the live status row can
    /// paint the payload's `context_window.used_percentage`. The runner sets it once at session
    /// start — only it knows the declared window (`JACK_CONTEXT_WINDOW` → `AgentConfig`). `None`
    /// leaves the window **unknown**: the row then draws no percentage, because the shipped 200k
    /// default is a fold assumption, not a measurement of this model.
    pub fn set_context_window(&self, window: Option<u64>) {
        *self.context_window.lock().unwrap() = window;
        self.draw();
    }

    /// #782: the pool the main thread is blocked on, if one is running — the open subtask count
    /// and the tool calls those subtasks have made.
    ///
    /// Read from the shared [`crate::PoolWait`] rather than from any rendered row: the pool blocks
    /// the turn thread inside one call, so nothing is pushed while it runs and the counts are the
    /// only live source there is.
    fn pool_wait_on(&self) -> Option<WaitingOn> {
        let (subtasks, tools, elapsed) = self.pool_wait.snapshot()?;
        Some(WaitingOn {
            name: match subtasks {
                1 => "1 subtask".to_string(),
                n => format!("{n} subtasks"),
            },
            tools,
            elapsed: Some(elapsed),
            rows: self.pool_wait.rows(),
        })
    }

    /// #373: the sub-agent the lead is waiting on, if any — the most recently spawned child that
    /// has not finished, with the tool count its `AgentToolCall` events have raised. `None` once
    /// every child has reported, so the wait segment disappears with the wait it described.
    ///
    /// #433: a **settled** child is excluded. Its model loop has stopped, so the lead is no longer
    /// waiting on it — only the §13 memory write it is inside, which is not work the footer can
    /// name. The dogfood run drew `waiting on general-purpose · 51 tools` for over two hours on a
    /// worker that had finished and pushed.
    fn waiting_on(&self) -> Option<WaitingOn> {
        let agents = self.agent_rows.lock().unwrap();
        agents
            .iter()
            .rev()
            .find(|agent| agent.finished.is_none() && !agent.settled)
            .map(|agent| WaitingOn {
                name: agent.kind.clone(),
                tools: agent.tools,
                // The row shows this child's tool count; its own age is not drawn today.
                elapsed: None,
                // Only a pool wait carries per-row state; this is the single-child shape.
                rows: Vec::new(),
            })
    }

    /// Milliseconds since the live turn started, on the same clock `draw` refreshes `elapsed_ms`
    /// from — `0` when no turn is in flight.
    fn turn_elapsed_ms(&self) -> u64 {
        let pinned = self.elapsed_now();
        self.turn_started.lock().unwrap().map_or(0, |started| {
            pinned.unwrap_or_else(|| started.elapsed().as_millis() as u64)
        })
    }

    /// #133: the clock the chip's dots step on. While a turn runs this is the turn's own elapsed
    /// figure — the very value the main spinner steps on — so the two marks advance in lockstep
    /// instead of against each other. With no turn (the operator is idle and only background work
    /// continues, the case the issue is about) it is the time since the first frame that had
    /// something to animate, so the dots still move without borrowing a clock that is not running.
    fn chip_anim_ms(&self, turn_running: bool) -> u64 {
        if turn_running {
            return self.turn_elapsed_ms();
        }
        let pinned = self.elapsed_now();
        let mut cell = self.chip_anim_since.lock().unwrap();
        let started = cell.get_or_insert_with(Instant::now);
        pinned.unwrap_or_else(|| started.elapsed().as_millis() as u64)
    }

    /// The elapsed figure this renderer should draw (#437): the per-instance test pin when one is
    /// set, else the harness's process-global [`ELAPSED_ENV`], else `None` (read the real clock).
    #[cfg_attr(not(test), allow(unused_variables))]
    fn elapsed_now(&self) -> Option<u64> {
        #[cfg(test)]
        if let Some(ms) = *self.elapsed_pin.lock().unwrap() {
            return Some(ms);
        }
        pinned_elapsed(std::env::var(ELAPSED_ENV).ok().as_deref())
    }

    /// #295-U2 stall cue: record that a new token arrived for `turn` (a streamed delta), or that
    /// the provider's completion count moved. A frame for a turn that is not in flight is ignored.
    fn note_token_activity(&self, turn: u64) {
        let elapsed = self.turn_elapsed_ms();
        let mut working = self.working.lock().unwrap();
        if let Some((live_turn, metrics)) = working.as_mut() {
            if *live_turn == turn {
                metrics.last_token_at_ms = Some(elapsed);
            }
        }
    }

    /// The context-window **used percentage** for a model call that reported `input_tokens`
    /// (#431, T2-5): `input / window × 100`, clamped `0..=100`. `None` unless **both** a declared
    /// window and a non-zero prompt size are known — the row then draws nothing, never a
    /// fabricated `0%`. `input_tokens` is the call's prompt size, i.e. the context it sent.
    fn context_used_pct(&self, input_tokens: u64) -> Option<f64> {
        let window = (*self.context_window.lock().unwrap())?;
        if window == 0 || input_tokens == 0 {
            return None;
        }
        Some((input_tokens as f64 / window as f64 * 100.0).clamp(0.0, 100.0))
    }

    /// The composer's current text (#213). The interactive key reader keeps its own editing buffer
    /// and reads this back after the completion dropdown handles a key, so the two cannot desync —
    /// e.g. an Enter that accepts `/quit` must leave the reader's buffer holding `/quit`, not `/q`.
    #[must_use]
    pub fn composer_text(&self) -> String {
        self.composer.lock().unwrap().clone()
    }

    /// Handle a mouse interaction (#200, #343, #363): the wheel scrolls the transcript; a left
    /// press in the transcript starts a text selection, a drag extends it, and the release copies
    /// the selected text (OSC 52) and clears the selection. A selection therefore exists ONLY
    /// while the left button is held — with no button down a wheel event only scrolls, and a
    /// press-and-release on one cell copies nothing. A press in the composer still places its
    /// caret. A press on the jump-to-live pill returns to the live tail.
    pub fn on_mouse(&self, hint: MouseHint) {
        match hint {
            // #351: while a drag is held the wheel EXTENDS the selection instead of discarding
            // it — it scrolls the pinned view and drags the moving end along the edge it moved
            // toward, the same gesture as dragging past the pane edge. #363: the `is_some()` test
            // is the whole "button held" condition, because nothing else leaves a selection open —
            // release and `Esc` both clear it, so a wheel with no button down takes the else arm
            // and only scrolls.
            MouseHint::ScrollUp => {
                if self.selection.lock().unwrap().is_some() {
                    self.selection_scroll(-3, true);
                } else {
                    self.scroll_up(3);
                }
            }
            MouseHint::ScrollDown => {
                if self.selection.lock().unwrap().is_some() {
                    self.selection_scroll(3, false);
                } else {
                    self.scroll_down(3);
                }
            }
            MouseHint::Down(col, row) => {
                if let Some(pill) = self.pill_rect() {
                    if row == pill.y && col >= pill.x && col < pill.x + pill.width {
                        self.scroll_to_live();
                        return;
                    }
                }
                // #913: the `run:` chip IS the way into the background-task panel — clicking it is
                // the same control the chord drives. Checked against the rect the last frame
                // painted, so it can only fire on a cell the operator can actually see, and a
                // press on it never starts a text selection.
                if let Some(chip) = *self.background_chip_rect.lock().unwrap() {
                    if row == chip.y && col >= chip.x && col < chip.x + chip.width {
                        *self.background_list_open.lock().unwrap() = true;
                        return;
                    }
                }
                // #387: a click on an agent row in the pinned activity pane opens that agent's
                // transcript — a control, so the press never starts a text selection. The pane is
                // full width, so only the row is tested. Any view (main or another agent) can
                // click straight to a row.
                if let Some(id) = self.agent_at_row(row) {
                    self.enter_agent(&id);
                    return;
                }
                if let Some(point) = self.view_point(col, row) {
                    // #358: a click on a collapsible row toggles THAT block — it is a control, not
                    // text to drag-select, so the press is consumed here rather than starting a
                    // selection. The click also parks the keyboard focus on the block it toggled.
                    // #387: block indices address MAIN's tables, so they are never consulted while
                    // an agent transcript is on screen.
                    let block = if self.agent_view_open() {
                        None
                    } else {
                        self.block_at(point.line)
                    };
                    if let Some(block) = block {
                        *self.focus.lock().unwrap() = Some(block);
                        self.toggle_block(block);
                        return;
                    }
                    self.selection_start(col, row);
                } else {
                    self.click_composer(col);
                }
            }
            MouseHint::Drag(col, row) => self.selection_extend(col, row),
            MouseHint::Up(col, row) => self.selection_finish(col, row),
        }
    }

    /// Scroll the transcript up, toward older content, by `n` rows (#200). The view stops
    /// following the tail the moment it moves; `End` (or scrolling back to the bottom) resumes.
    pub fn scroll_up(&self, n: u16) {
        let (tail, _) = self.tail_bounds();
        let mut off = self.scroll_offset.lock().unwrap();
        let cur = (*off).unwrap_or(tail);
        *off = Some(cur.saturating_sub(n as usize));
        drop(off);
        self.draw();
    }

    /// Scroll the transcript down, toward the newest content, by `n` rows (#200). Reaching the
    /// bottom goes live again and clears the pill.
    pub fn scroll_down(&self, n: u16) {
        let (tail, _) = self.tail_bounds();
        let mut off = self.scroll_offset.lock().unwrap();
        let mut live = false;
        if let Some(o) = *off {
            let next = o.saturating_add(n as usize);
            if next >= tail {
                *off = None;
                live = true;
            } else {
                *off = Some(next);
            }
        }
        drop(off);
        if live {
            self.go_live();
        }
        self.draw();
    }

    /// The last wrapped-row offset a scrollable view can show, plus the view height, from the last
    /// frame — what a scroll gesture converts into an absolute offset while the view is live.
    fn tail_bounds(&self) -> (usize, u16) {
        let view = *self.last_view_rows.lock().unwrap();
        let total = *self.last_total_rows.lock().unwrap();
        (total.saturating_sub(view as usize), view)
    }

    /// Jump to the live tail (#343): follow the newest content, drop the pill and the selection —
    /// a highlight pinned to rows that are about to move would only mislead.
    fn scroll_to_live(&self) {
        *self.scroll_offset.lock().unwrap() = None;
        self.go_live();
        self.draw();
    }

    /// Clear the per-view chrome that only makes sense while the view is pinned.
    fn go_live(&self) {
        *self.unseen.lock().unwrap() = false;
        *self.selection.lock().unwrap() = None;
    }

    /// Apply a key-driven scroll request (#202). `Home` jumps to the top; `End` returns to the live
    /// tail. The only difference between the arrows and PgUp/PgDn is one line vs a page.
    pub fn scroll(&self, cmd: ScrollCmd) {
        // #319: while the card pager is open it owns the scroll keys — the transcript is not on
        // screen, so moving its offset would be an invisible edit the operator cannot see.
        if self.card_pager.lock().unwrap().is_some() {
            let mut s = self.card_pager_scroll.lock().unwrap();
            match cmd {
                ScrollCmd::LineUp => *s = s.saturating_add(1),
                ScrollCmd::LineDown => *s = s.saturating_sub(1),
                ScrollCmd::PageUp => *s = s.saturating_add(10),
                ScrollCmd::PageDown => *s = s.saturating_sub(10),
                ScrollCmd::Home => *s = 0,
                ScrollCmd::End => *s = u16::MAX,
            }
            drop(s);
            self.draw();
            return;
        }
        match cmd {
            ScrollCmd::LineUp => self.scroll_up(1),
            ScrollCmd::LineDown => self.scroll_down(1),
            ScrollCmd::PageUp => self.scroll_up(10),
            ScrollCmd::PageDown => self.scroll_down(10),
            // `Home` = the whole transcript back; the offset clamps against the live line count in
            // `draw`, so a very large value is exactly "the top".
            ScrollCmd::Home => self.scroll_up(u16::MAX),
            ScrollCmd::End => self.scroll_to_live(),
        }
    }

    /// The jump-to-live pill's rectangle, when it is up (#343) — a press inside it returns to the
    /// live tail. Centred on the transcript pane's bottom row, directly above the composer rule.
    fn pill_rect(&self) -> Option<Rect> {
        let pinned = self.scroll_offset.lock().unwrap().is_some();
        if !pinned || !*self.unseen.lock().unwrap() {
            return None;
        }
        let view = self.selection_view.lock().unwrap();
        let area = view.as_ref()?.area;
        let width = PILL_LABEL.chars().count() as u16;
        if area.height == 0 || area.width <= width {
            return None;
        }
        Some(Rect {
            x: area.x + (area.width - width) / 2,
            y: area.y + area.height - 1,
            width,
            height: 1,
        })
    }

    /// Map an absolute terminal cell to a [`SelectionPoint`] inside the transcript pane, or `None`
    /// when the cell is outside it (the composer, the status row, the header).
    fn view_point(&self, col: u16, row: u16) -> Option<SelectionPoint> {
        let view = self.selection_view.lock().unwrap();
        let v = view.as_ref()?;
        if v.rows.is_empty() || row < v.area.y || row >= v.area.y + v.area.height {
            return None;
        }
        let r = (row - v.area.y).min(v.rows.len() as u16 - 1) as usize;
        let col = col
            .saturating_sub(v.area.x)
            .min(v.area.width.saturating_sub(1));
        let row = &v.rows[r];
        Some(SelectionPoint {
            line: row.line,
            wrap: row.wrap,
            col,
        })
    }

    /// The pane's first or last drawn row as a [`SelectionPoint`] (#351) — where a drag that runs
    /// past the pane edge, or a wheel turned mid-drag, parks the moving end while the view scrolls.
    fn view_edge_point(&self, top: bool, col: u16) -> Option<SelectionPoint> {
        let view = self.selection_view.lock().unwrap();
        let v = view.as_ref()?;
        let row = if top { v.rows.first()? } else { v.rows.last()? };
        Some(SelectionPoint {
            line: row.line,
            wrap: row.wrap,
            col: col.min(v.area.width.saturating_sub(1)),
        })
    }

    /// Move the pinned offset by `delta` rows (#351) without ever going live — a selection keeps
    /// the view pinned even when it is dragged or wheeled back to the newest row, because going
    /// live would clear it. Returns whether the frame moved.
    fn scroll_pinned(&self, delta: isize) -> bool {
        let (tail, _) = self.tail_bounds();
        let mut off = self.scroll_offset.lock().unwrap();
        let cur = off.unwrap_or(tail);
        let next = (cur as isize + delta).clamp(0, tail as isize) as usize;
        let moved = next != cur;
        *off = Some(next);
        moved
    }

    /// Begin a selection at an absolute terminal cell (#343). The selection lives only until the
    /// release that copies it (#363). Starting it **pins the view** at its current offset, so
    /// output arriving mid-drag cannot move the text under the pointer.
    fn selection_start(&self, col: u16, row: u16) {
        let Some(at) = self.view_point(col, row) else {
            return;
        };
        // Pin BEFORE publishing the selection, so the very next frame already holds position.
        let need_pin = self.scroll_offset.lock().unwrap().is_none();
        if need_pin {
            let (tail, _) = self.tail_bounds();
            *self.scroll_offset.lock().unwrap() = Some(tail);
        }
        *self.selection.lock().unwrap() = Some(Selection {
            anchor: at,
            focus: at,
        });
        self.draw();
    }

    /// Extend the open selection to an absolute terminal cell (#343, auto-scroll #351). A drag
    /// past the pane's top or bottom edge scrolls the view that way and parks the moving end on
    /// the exposed row, so repeated drag events reach past a single screen. Because the endpoints
    /// are transcript coordinates, the part of the range already scrolled out stays selected — the
    /// tint follows the text, and the copy reads the whole span.
    ///
    /// The scroll step grows with how far past the edge the pointer has been dragged (#351): one
    /// row at the boundary, more the further out, so dragging well beyond the pane crosses a long
    /// transcript quickly instead of at a flat row per event. See [`edge_scroll_step`].
    fn selection_extend(&self, col: u16, row: u16) {
        if self.selection.lock().unwrap().is_none() {
            return;
        }
        let Some(area) = self.selection_view.lock().unwrap().as_ref().map(|v| v.area) else {
            return;
        };
        if area.height == 0 {
            return;
        }
        let edge = if row < area.y {
            Some(true)
        } else if row >= area.y + area.height {
            Some(false)
        } else {
            None
        };
        if let Some(top) = edge {
            let last = area.y + area.height - 1;
            let step = edge_scroll_step(edge_distance(top, area.y, last, row));
            self.scroll_pinned(if top { -step } else { step });
            self.draw();
        }
        let point = match edge {
            Some(top) => self.view_edge_point(top, col),
            None => self.view_point(col, row),
        };
        if let Some(at) = point {
            if let Some(sel) = self.selection.lock().unwrap().as_mut() {
                sel.focus = at;
            }
            self.draw();
        }
    }

    /// Wheel mid-drag (#351): scroll the pinned view and drag the moving end along the edge the
    /// wheel moved toward, exactly like a pointer held past that edge.
    fn selection_scroll(&self, rows: isize, top: bool) {
        self.scroll_pinned(rows);
        self.draw();
        let col = self
            .selection
            .lock()
            .unwrap()
            .map_or(0, |sel| sel.focus.col);
        if let Some(at) = self.view_edge_point(top, col) {
            if let Some(sel) = self.selection.lock().unwrap().as_mut() {
                sel.focus = at;
            }
            self.draw();
        }
    }

    /// Cancel a mouse drag in progress (#363): drop the selection without copying anything, so the
    /// `Esc` that cancels a drag leaves no highlight and writes no clipboard. Returns whether a
    /// drag was actually open — the caller lets an `Esc` with no drag keep its other meanings.
    pub fn cancel_selection(&self) -> bool {
        let open = self.selection.lock().unwrap().take().is_some();
        if open {
            self.draw();
        }
        open
    }

    /// Finish the open selection (#343) and clear it (#363): copy the selected text (OSC 52, plus
    /// a clipboard tool when one is present) and show the `copied N chars` hint. A selection now
    /// exists only while the button is held, so the highlight goes away on the release itself — a
    /// press and release on the same cell is an anchor with no span: it copies nothing and shows
    /// no hint. The view stays pinned if output arrived during the drag; otherwise it resumes
    /// following the tail.
    fn selection_finish(&self, col: u16, row: u16) {
        if let Some(at) = self.view_point(col, row) {
            if let Some(sel) = self.selection.lock().unwrap().as_mut() {
                sel.focus = at;
            }
        }
        let sel = self.selection.lock().unwrap().take();
        let text = match sel {
            Some(s) if s.anchor != s.focus => self.selection_text(s),
            _ => String::new(),
        };
        if !text.is_empty() {
            self.copy_to_clipboard(&text);
            let chars = text.chars().count();
            *self.copy_hint.lock().unwrap() =
                Some((format!("copied {chars} chars"), Instant::now()));
        }
        // No new output arrived while the drag was held: the frame is still at the tail, so go
        // live again rather than leaving the user pinned at the bottom of the history.
        let (tail, _) = self.tail_bounds();
        let still_at_tail = {
            let mut off = self.scroll_offset.lock().unwrap();
            if off.as_ref().is_some_and(|o| *o >= tail) {
                *off = None;
                true
            } else {
                false
            }
        };
        if still_at_tail {
            self.go_live();
        }
        self.draw();
    }

    /// The text a selection covers (#343), read from the **transcript** rather than the visible
    /// frame (#351): a range whose top or bottom has scrolled out is still copied whole. The
    /// selected lines are re-rendered at the pane's width with the same wrap the pane draws, then
    /// joined as the screen writes them — a soft-wrapped line stays one line.
    fn selection_text(&self, sel: Selection) -> String {
        let Some(width) = self
            .selection_view
            .lock()
            .unwrap()
            .as_ref()
            .map(|v| v.area.width)
        else {
            return String::new();
        };
        if width == 0 {
            return String::new();
        }
        // `heights` takes the transcript lock itself, so it must run before we hold it.
        let heights = self.heights(width);
        let (a, b) = ordered_selection(sel);
        let (source, fold_flags): (Vec<Line<'static>>, Vec<FoldKind>) = {
            let transcript = self.transcript.lock().unwrap();
            let last = b.line.min(transcript.len().saturating_sub(1));
            if transcript.is_empty() || a.line > last {
                return String::new();
            }
            // #295/U8: which of those rows are fold continuations, read WITH the rows and in the
            // same order the mutations write them (transcript first, then the flag table), so the
            // two can never be read out of step.
            let folds = self.fold_rows.lock().unwrap();
            (
                transcript[a.line..=last].to_vec(),
                (a.line..=last)
                    .map(|i| folds.get(i).copied().unwrap_or_default())
                    .collect(),
            )
        };
        let theme = self.theme.lock().unwrap().clone();
        let lines: Vec<Line<'static>> = source
            .into_iter()
            .map(|line| decorate_row(line, width, &theme))
            .collect();
        let height: usize = (a.line..a.line + lines.len())
            .map(|i| heights.get(i).copied().unwrap_or(1) as usize)
            .sum();
        if height == 0 {
            return String::new();
        }
        let area = Rect::new(0, 0, width, u16::try_from(height).unwrap_or(u16::MAX));
        let mut buf = Buffer::empty(area);
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(area, &mut buf);
        // Walk the re-rendered rows back into (line, wrap) coordinates so the endpoints — which
        // name content, not screen rows — address the same cells the pane drew.
        let mut rows: Vec<SelectionRow> = Vec::with_capacity(height);
        let mut line = a.line;
        let mut wrap: u16 = 0;
        let mut left = heights.get(line).copied().unwrap_or(1).max(1);
        for y in 0..area.height {
            let mut cells = Vec::with_capacity(width as usize);
            for x in 0..width {
                match buf[(x, y)].symbol().chars().next() {
                    Some(ch) => cells.push(ch),
                    None => cells.push(CELL_CONTINUATION),
                }
            }
            rows.push(SelectionRow {
                line,
                wrap,
                cells,
                continuation: wrap > 0,
                fold: fold_flags.get(line - a.line).copied().unwrap_or_default(),
            });
            wrap += 1;
            left -= 1;
            if left == 0 {
                line += 1;
                wrap = 0;
                left = heights.get(line).copied().unwrap_or(1).max(1);
            }
        }
        join_rows(&rows, &a, &b)
    }

    /// Copy `text` to the user's clipboard (#343): emit OSC 52 to the terminal, and — when a
    /// display server and a clipboard tool are present — also feed that tool, so a terminal that
    /// drops OSC 52 still copies. Both are best-effort; neither failure is surfaced.
    fn copy_to_clipboard(&self, text: &str) {
        use std::io::Write as _;
        let mut out = std::io::stdout();
        if crossterm::tty::IsTty::is_tty(&out) {
            let _ = out.write_all(&osc52(text));
            let _ = out.flush();
        }
        // Clipboard tools need a display to talk to; a bare pty session has none.
        if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
            return;
        }
        let Some((cmd, args)) = clipboard_tool() else {
            return;
        };
        let payload = text.to_owned();
        let _ = std::thread::spawn(move || {
            use std::process::{Command, Stdio};
            let Ok(mut child) = Command::new(cmd)
                .args(args)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            else {
                return;
            };
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(payload.as_bytes());
            }
            let _ = child.wait();
        });
    }

    /// Toggle the full-screen transcript scrollback view (**T-44**) and redraw. The interactive key
    /// reader calls this on `Ctrl-O`. While the view is on, [`TuiUi::draw`] renders the transcript
    /// alone — filling the frame, with the prompt screen's header, composer and status rows hidden
    /// — so a long history can be read back without the prompt in the way; toggling again restores
    /// the prompt screen. A pending dialog/rewind overlay is still drawn on top, so a decision the
    /// user is mid-answer on is never hidden behind the transcript.
    pub fn toggle_transcript_screen(&self) {
        {
            let mut on = self.transcript_screen.lock().unwrap();
            *on = !*on;
        }
        self.draw();
    }

    /// Whether the full-screen transcript scrollback view is currently on (**T-44**).
    #[must_use]
    pub fn transcript_screen(&self) -> bool {
        *self.transcript_screen.lock().unwrap()
    }

    /// Place the composer caret at terminal column `col` (#200). The composer text starts just past
    /// the prompt lead, so the hit test subtracts the **real** lead width (#738): `2` for the
    /// `❯ ` every other theme draws, the `[<nick>] > ` label's width under the opt-in `irc`
    /// theme. #354: shell mode paints `user〄host:~/cwd$ `, so the hit test uses that measured
    /// width and skips the hidden mode-switching `!` when mapping back to the buffer.
    pub fn click_composer(&self, col: u16) {
        let text = self.composer.lock().unwrap().clone();
        let len = text.chars().count() as u16;
        let theme = self.theme.lock().unwrap().clone();
        let lead = if shell_mode(&text) {
            self.shell_prompt(&theme).1
        } else {
            let nick = self.nick.lock().unwrap().clone();
            composer_lead_width(&theme, &nick)
        };
        let shown = col.saturating_sub(lead);
        let idx = match shell_composer_display(&text) {
            Some((shown_text, bang)) => {
                let shown_len = shown_text.chars().count() as u16;
                let at = shown.min(shown_len);
                if at >= bang as u16 {
                    (at + 1).min(len)
                } else {
                    at.min(len)
                }
            }
            None => shown.min(len),
        };
        *self.composer_cursor.lock().unwrap() = idx;
        self.draw();
    }

    /// Queue an answer for the next [`Ui::request_permission`] call (see the field docs).
    pub fn queue_permission_decision(&self, decision: PermissionDecision) {
        self.scripted_decisions.lock().unwrap().push_back(decision);
    }

    /// Queue an answer for the next [`TuiUi::ask_workspace_trust`] (#202) — the chosen option index.
    pub fn queue_trust_answer(&self, index: usize) {
        self.scripted_trust.lock().unwrap().push_back(index);
    }

    /// Ask the workspace-trust question (#202) as an overlay and return the chosen option index, or
    /// `None` when **no answer** was obtained — fail **closed**, so a caller MUST treat `None` as
    /// "do not trust" (a trust prompt must never silently become a grant). Mirrors
    /// [`Ui::request_permission`]'s overlay + scripted-answer machinery; the live key capture that
    /// fills the answer is the interactive runner's (#77), so a non-interactive renderer returns
    /// `None`.
    pub fn ask_workspace_trust(&self, cwd: &std::path::Path) -> Option<usize> {
        *self.pending_dialog.lock().unwrap() = Some(PermissionDialog::workspace_trust(cwd));
        self.draw();
        let answer = self.scripted_trust.lock().unwrap().pop_front();
        *self.pending_dialog.lock().unwrap() = None;
        self.draw();
        answer
    }

    /// Show the workspace-trust dialog (#202) as the pending overlay, its selection reset to
    /// option 1. The CALLER drives it with real keys ([`TuiUi::dialog_move`] /
    /// [`TuiUi::dialog_selected`]) and closes it with [`TuiUi::clear_dialog`] — the minimal live
    /// capture that #77's input loop generalizes. Nothing here answers by itself, so nothing can
    /// grant trust by default.
    pub fn render_workspace_trust(&self, cwd: &std::path::Path) {
        *self.pending_dialog.lock().unwrap() = Some(PermissionDialog::workspace_trust(cwd));
        *self.dialog_selected.lock().unwrap() = 1;
        self.draw();
    }

    /// Move the open dialog's selection by `delta` rows, clamped to its option count (#202/#77).
    pub fn dialog_move(&self, delta: i32) {
        let n = self
            .pending_dialog
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.options.len())
            .unwrap_or(1)
            .max(1);
        let mut sel = self.dialog_selected.lock().unwrap();
        *sel = (*sel as i32 + delta).clamp(1, n as i32) as usize;
        drop(sel);
        self.draw();
    }

    /// The open dialog's selected option, **1-based** (#202/#77).
    pub fn dialog_selected(&self) -> usize {
        *self.dialog_selected.lock().unwrap()
    }

    /// Whether a **permission dialog** is the pending overlay right now (#247).
    ///
    /// The live key reader asks this to decide whether to divert a keystroke to the modal instead
    /// of the composer. The workspace-trust prompt uses the same `pending_dialog` slot, but it is
    /// answered BEFORE `run_interactive` starts the key-reader loop, so during the loop this is
    /// true only while a tool's permission prompt is on screen.
    #[must_use]
    pub fn modal_is_permission(&self) -> bool {
        self.pending_dialog.lock().unwrap().is_some()
    }

    /// Whether the **/rewind picker** is the pending overlay right now (#247).
    #[must_use]
    pub fn modal_is_rewind(&self) -> bool {
        self.pending_rewind.lock().unwrap().is_some()
    }

    /// Whether ANY overlay owns the screen right now (#799) — the one question an idle-wake asks.
    ///
    /// The per-dialog predicates above are what the key reader needs (each decides how a keystroke
    /// is routed); a wake only cares that *something* is modal, because every overlay's keystrokes
    /// belong to the overlay and a turn started underneath one would take the pane by surprise.
    /// A new overlay must be added here, which is why this reads the slots directly rather than
    /// OR-ing the named methods whose membership could drift.
    #[must_use]
    pub fn modal_open(&self) -> bool {
        self.pending_dialog.lock().unwrap().is_some()
            || self.pending_rewind.lock().unwrap().is_some()
            || self.pending_question.lock().unwrap().is_some()
            || self.pending_mode_confirm.lock().unwrap().is_some()
            || self.pending_model.lock().unwrap().is_some()
            || self.pending_session.lock().unwrap().is_some()
            || self.pending_menu.lock().unwrap().is_some()
    }

    /// Close the open dialog and redraw (#202/#77).
    pub fn clear_dialog(&self) {
        *self.pending_dialog.lock().unwrap() = None;
        self.draw();
    }

    /// Queue an [`InputEvent`] for the next [`Ui::next_input`] (#77). The live reader that fills
    /// this from a real keypress lands with the interactive runner; this makes the seam drivable.
    pub fn queue_input(&self, event: InputEvent) {
        self.input_queue.lock().unwrap().push_back(event);
    }

    /// Build the permission dialog for `request` and draw it as the pending overlay (#75),
    /// leaving it open (unlike [`Ui::request_permission`], which resolves and clears it).
    pub fn render_permission(&self, request: &PermissionRequest) {
        *self.pending_dialog.lock().unwrap() = Some(PermissionDialog::from_request(request));
        *self.dialog_selected.lock().unwrap() = 1;
        self.draw();
    }

    /// Queue an answer for the next [`Ui::request_rewind`] call (#232). Empty ⇒ fail-safe cancel.
    pub fn queue_rewind_choice(&self, choice: RewindChoice) {
        self.scripted_rewinds.lock().unwrap().push_back(choice);
    }

    /// Build the rewind picker for `checkpoints` and draw it as the pending overlay (#232),
    /// leaving it open (unlike [`Ui::request_rewind`], which resolves and clears it).
    pub fn render_rewind(&self, checkpoints: &[Checkpoint]) {
        *self.pending_rewind.lock().unwrap() = Some(RewindDialog::from_checkpoints(checkpoints));
        *self.rewind_selected.lock().unwrap() = 1;
        self.draw();
    }

    /// Build the `AskUserQuestion` dialog for `questions` and draw it as the pending overlay
    /// (#431), leaving it open — the driver answers it with [`TuiUi::apply_question_key`].
    pub fn render_question(&self, questions: Vec<crate::DialogQuestion>) {
        *self.pending_question.lock().unwrap() = Some(QuestionDialog::from_questions(questions));
        self.draw();
    }

    /// Whether a question dialog is open — the key reader asks this before routing a key (#431).
    pub fn modal_is_question(&self) -> bool {
        self.pending_question.lock().unwrap().is_some()
    }

    /// Close the open question dialog and redraw.
    pub fn clear_question(&self) {
        *self.pending_question.lock().unwrap() = None;
        self.draw();
    }

    /// Apply one dialog key to the open question dialog (#431), mirroring
    /// [`TuiUi::apply_rewind_key`].
    ///
    /// Returns the [`QuestionOutcome`] when the key moved the dialog to a decision
    /// (`Answered`/`Declined`/`FreeText`/`Discuss`), and `None` while it is still being answered —
    /// including for a key that only moved the cursor (the caller redraws unconditionally, so a
    /// `Continue` needs no signal). On a decision the dialog is cleared and the frame redrawn.
    ///
    /// #899: `FreeText` and `Discuss` are DECISIONS, not redraws. `FreeText` only arrives once a
    /// non-empty field is submitted, so treating it like `Continue` (which this did before) left a
    /// fully typed answer sitting in a dialog that never closed.
    pub fn apply_question_key(&self, key: QuestionKey) -> Option<QuestionOutcome> {
        let mut pending = self.pending_question.lock().unwrap();
        let dialog = pending.as_mut()?;
        match dialog.apply(key) {
            QuestionOutcome::Continue => {
                drop(pending);
                self.draw();
                None
            }
            decided => {
                *pending = None;
                drop(pending);
                self.draw();
                Some(decided)
            }
        }
    }

    /// Type `c` into the open question dialog's inline field (#899) and redraw. A no-op when no
    /// field is open, so a stray printable character cannot corrupt the list.
    pub fn question_type(&self, c: char) {
        if let Some(dialog) = self.pending_question.lock().unwrap().as_mut() {
            dialog.type_char(c);
        }
        self.draw();
    }

    /// Paste `text` into the open question dialog's field as one edit (#899).
    pub fn question_paste(&self, text: &str) {
        if let Some(dialog) = self.pending_question.lock().unwrap().as_mut() {
            dialog.paste(text);
        }
        self.draw();
    }

    /// Backspace the open question dialog's field (#899).
    pub fn question_backspace(&self) {
        if let Some(dialog) = self.pending_question.lock().unwrap().as_mut() {
            dialog.backspace();
        }
        self.draw();
    }

    /// Whether the open question dialog's inline field is taking text (#899) — the key reader asks
    /// this before treating a printable key or a paste as a dialog verb.
    pub fn question_is_typing(&self) -> bool {
        self.pending_question
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|dialog| dialog.typing())
    }

    /// Move the open rewind picker's selection by `delta` rows, clamped to the checkpoint count
    /// (#232/#77).
    pub fn rewind_move(&self, delta: i32) {
        let n = self
            .pending_rewind
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.checkpoints.len())
            .unwrap_or(1)
            .max(1);
        let mut sel = self.rewind_selected.lock().unwrap();
        *sel = (*sel as i32 + delta).clamp(1, n as i32) as usize;
        drop(sel);
        self.draw();
    }

    /// Close the open rewind picker and redraw (#232/#77).
    pub fn clear_rewind(&self) {
        *self.pending_rewind.lock().unwrap() = None;
        self.draw();
    }

    /// Apply a key to the open rewind picker (#232 → #77), mirroring [`TuiUi::apply_dialog_key`].
    ///
    /// Returns the [`RewindChoice`] when the key resolves the picker (confirm/cancel), `None` when
    /// the key has no terminal meaning for the picker or no picker is open. On a choice the picker
    /// is cleared and the frame redrawn.
    pub fn apply_rewind_key(&self, key: crate::Key) -> Option<RewindChoice> {
        use crate::DialogKey;
        let intent = self.keymap.lock().unwrap().dialog(key)?;
        // No allow-always / amend / explain meaning in the picker; ignore those intents.
        if matches!(
            intent,
            DialogKey::AllowAlways | DialogKey::Amend | DialogKey::Explain
        ) {
            return None;
        }

        let selected = *self.rewind_selected.lock().unwrap();
        let mut pending = self.pending_rewind.lock().unwrap();
        let dialog = pending.as_ref()?;
        let choice = match intent {
            DialogKey::Cancel => RewindChoice::Cancel,
            DialogKey::Confirm => dialog.resolve(selected),
            _ => unreachable!("handled above"),
        };
        *pending = None;
        drop(pending);
        self.draw();
        Some(choice)
    }

    /// Show the permissive-mode opt-in dialog (T-41) as the pending overlay, its selection reset to
    /// option 1. The caller drives it with real keys ([`TuiUi::mode_confirm_move`] /
    /// [`TuiUi::apply_mode_confirm_key`]) and closes it with [`TuiUi::clear_mode_confirm`]. Nothing
    /// here answers by itself, so entering the most permissive mode is never granted without a
    /// keypress.
    pub fn render_mode_confirm(&self) {
        *self.pending_mode_confirm.lock().unwrap() = Some(PermissionDialog::permissive_optin());
        *self.mode_confirm_selected.lock().unwrap() = 1;
        self.draw();
    }

    /// Whether the **permissive-mode opt-in** dialog is the pending overlay right now (T-41).
    #[must_use]
    pub fn modal_is_mode_confirm(&self) -> bool {
        self.pending_mode_confirm.lock().unwrap().is_some()
    }

    /// Move the open mode-confirm dialog's selection by `delta` rows, clamped to its option count
    /// (T-41).
    pub fn mode_confirm_move(&self, delta: i32) {
        let n = self
            .pending_mode_confirm
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.options.len())
            .unwrap_or(1)
            .max(1);
        let mut sel = self.mode_confirm_selected.lock().unwrap();
        *sel = (*sel as i32 + delta).clamp(1, n as i32) as usize;
        drop(sel);
        self.draw();
    }

    /// The open mode-confirm dialog's selected option, **1-based** (T-41).
    #[must_use]
    pub fn mode_confirm_selected(&self) -> usize {
        *self.mode_confirm_selected.lock().unwrap()
    }

    /// Close the open mode-confirm dialog and redraw (T-41).
    pub fn clear_mode_confirm(&self) {
        *self.pending_mode_confirm.lock().unwrap() = None;
        self.draw();
    }

    /// Apply a key to the open mode-confirm dialog (T-41), mirroring [`TuiUi::apply_rewind_key`].
    ///
    /// Returns the human's answer — `Some(true)` when they accept option 1 (enter the most
    /// permissive mode), `Some(false)` on a cancel (`Esc`) or the "keep asking" option — and clears
    /// the dialog. `None` when the key has no terminal meaning here or no dialog is open.
    /// `Ctrl-C` answers **no**, matching the T-38 rule for an open dialog.
    pub fn apply_mode_confirm_key(&self, key: crate::Key) -> Option<bool> {
        use crate::DialogKey;
        // T-38/T-49: `Ctrl-C` answers **no** because the live table binds it to Cancel — the same
        // intent as `Esc`. A user who rebinds/unbinds it changes that, exactly as for the other
        // dialog keys; there is no second hard-coded authority here.
        let intent = self.keymap.lock().unwrap().dialog(key)?;
        // Only confirm/cancel are meaningful for a yes/no opt-in; `Tab`/`shift+tab`/`ctrl+e` are not.
        if !matches!(intent, DialogKey::Confirm | DialogKey::Cancel) {
            return None;
        }
        let selected = *self.mode_confirm_selected.lock().unwrap();
        let mut pending = self.pending_mode_confirm.lock().unwrap();
        pending.as_ref()?;
        let accepted = matches!(intent, DialogKey::Confirm) && selected == 1;
        *pending = None;
        drop(pending);
        self.draw();
        Some(accepted)
    }

    /// Whether the **`/model` picker** is the pending overlay right now (#507).
    #[must_use]
    pub fn modal_is_model(&self) -> bool {
        self.pending_model.lock().unwrap().is_some()
    }

    /// Build the `/model` picker over `choices`, showing `current`, and draw it as the pending
    /// overlay (#507), leaving it open — the key reader answers it ([`TuiUi::apply_model_key`]).
    pub fn render_model(&self, current: &str, choices: &[String]) {
        *self.pending_model.lock().unwrap() =
            Some(ModelPicker::new(current.to_string(), choices.to_vec()));
        *self.model_selected.lock().unwrap() = 1;
        self.draw();
    }

    /// Move the open `/model` picker's selection by `delta` rows, clamped to its choice count.
    pub fn model_move(&self, delta: i32) {
        let n = self
            .pending_model
            .lock()
            .unwrap()
            .as_ref()
            .map(|d| d.choices.len())
            .unwrap_or(1)
            .max(1);
        let mut selected = self.model_selected.lock().unwrap();
        *selected = (*selected as i32 + delta).clamp(1, n as i32) as usize;
        drop(selected);
        self.draw();
    }

    /// Close the open `/model` picker and redraw.
    pub fn clear_model(&self) {
        *self.pending_model.lock().unwrap() = None;
        self.draw();
    }

    /// Apply a key to the open `/model` picker (#507), mirroring [`TuiUi::apply_rewind_key`].
    ///
    /// Returns the [`ModelChoice`] when the key resolves the picker (confirm/cancel), `None` while
    /// it only moved the cursor or has no terminal meaning here. On a choice the picker is cleared
    /// and the frame redrawn.
    pub fn apply_model_key(&self, key: crate::Key) -> Option<ModelChoice> {
        use crate::DialogKey;
        let intent = self.keymap.lock().unwrap().dialog(key)?;
        // No allow-always / amend / explain meaning in the picker; ignore those intents.
        if matches!(
            intent,
            DialogKey::AllowAlways | DialogKey::Amend | DialogKey::Explain
        ) {
            return None;
        }
        let selected = *self.model_selected.lock().unwrap();
        let mut pending = self.pending_model.lock().unwrap();
        let picker = pending.as_ref()?;
        let choice = match intent {
            DialogKey::Cancel => ModelChoice::Cancel,
            DialogKey::Confirm => picker.resolve(selected),
            _ => unreachable!("handled above"),
        };
        *pending = None;
        drop(pending);
        self.draw();
        Some(choice)
    }

    /// Whether the **`/takeover session` picker** is the pending overlay right now (#589).
    #[must_use]
    pub fn modal_is_session(&self) -> bool {
        self.pending_session.lock().unwrap().is_some()
    }

    /// Build the `/takeover session` picker over `rows` and draw it as the pending overlay
    /// (#589), leaving it open — the key reader answers it ([`TuiUi::apply_session_key`]).
    ///
    /// The rows are already formatted by the caller, which is the only code that reads the
    /// filesystem: this side owns presentation and the cursor, never a scan.
    pub fn render_session(&self, rows: Vec<SessionRow>) {
        *self.pending_session.lock().unwrap() = Some(SessionPicker::new(rows));
        *self.session_selected.lock().unwrap() = 1;
        self.draw();
    }

    /// Build the **`/resume` picker** over `rows` and draw it as the pending overlay (#693).
    ///
    /// The same overlay, the same cursor and the same renderer state as [`Self::render_session`];
    /// only the picker's MODE differs, because the resume surface has its own grammar (typing
    /// filters, Enter resumes, Esc cancels) and resolves to a different choice. A separate method
    /// rather than a bool parameter so every call site says which surface it is raising.
    pub fn render_resume_session(&self, rows: Vec<SessionRow>) {
        self.render_resume_session_filtered(rows, None);
    }

    /// The same picker, opened with a filter already typed (#870 item 4).
    ///
    /// `jack --resume <word>` that matches no single session, or more than one, opens this surface
    /// on `word` rather than on the whole list: the operator named a session, so the sessions whose
    /// row carries that word are the answer's candidates. The filter is armed but NOT editing — a
    /// keystroke still narrows it (the resume grammar types into the filter), while Enter takes the
    /// row under the cursor, which `render_resume_session` alone would have lost.
    pub fn render_resume_session_filtered(&self, rows: Vec<SessionRow>, filter: Option<&str>) {
        let mut picker = SessionPicker::new_resume(rows);
        if let Some(word) = filter {
            for c in word.chars() {
                picker.filter_push(c);
            }
        }
        *self.pending_session.lock().unwrap() = Some(picker);
        *self.session_selected.lock().unwrap() = 1;
        self.draw();
    }

    /// Close the open session picker and redraw.
    pub fn clear_session(&self) {
        *self.pending_session.lock().unwrap() = None;
        self.draw();
    }

    /// Apply a key to the open `/takeover session` picker (#589).
    ///
    /// Unlike the `/model` picker this one is not limited to the dialog map: the issue asks for
    /// `j`/`k` beside the arrows, `q` to quit, `/` to filter, `i`/`t` for detail and import, and
    /// Space/PgDn to page. So the raw [`crate::Key`] is read here and only Enter/Esc share the
    /// dialog map's meanings.
    ///
    /// Returns the [`SessionChoice`] when the key resolves the picker (import/cancel), `None`
    /// while it moved the cursor, changed the view, or typed into the filter.
    ///
    /// #896: a [`SessionChoice::Delete`] is reported but does NOT close the picker and does not
    /// clear it — the operator is usually removing several, so the surface stays up and the driver
    /// calls [`Self::session_deleted`] with the outcome.
    pub fn apply_session_key(&self, key: crate::Key) -> Option<SessionChoice> {
        let mut pending = self.pending_session.lock().unwrap();
        let picker = pending.as_mut()?;
        // The whole grammar lives on the picker so it is unit-tested without a terminal; this
        // method is the UI half — it owns the cursor's storage and the redraw.
        let mut cursor = *self.session_selected.lock().unwrap();
        let choice = picker.handle_key(key, &mut cursor);
        *self.session_selected.lock().unwrap() = cursor;
        if choice.is_some() && !matches!(choice, Some(SessionChoice::Delete { .. })) {
            *pending = None;
        }
        drop(pending);
        self.draw();
        choice
    }

    /// #896: drop `id` from the OPEN picker after its files are gone, and redraw.
    ///
    /// The cursor is pulled back inside the shortened list here rather than by the caller: it is
    /// this side's storage, and a cursor left past the end would make the next Enter resolve to
    /// nothing.
    pub fn session_deleted(&self, id: &str) {
        let mut pending = self.pending_session.lock().unwrap();
        let Some(picker) = pending.as_mut() else {
            return;
        };
        picker.remove_row(id);
        let len = picker.visible_len().max(1);
        let mut cursor = self.session_selected.lock().unwrap();
        *cursor = (*cursor).clamp(1, len);
        drop(cursor);
        drop(pending);
        self.draw();
    }

    /// Whether the **listings menu** (#847) is the pending overlay right now.
    #[must_use]
    pub fn modal_is_menu(&self) -> bool {
        self.pending_menu.lock().unwrap().is_some()
    }

    /// Open the listings menu on `tab` with `rows`, and the per-tab `counts` for the summary.
    ///
    /// Unlike the pickers this does not need a confirm slot: the actions live on each row
    /// ([`crate::asset_menu::RowAction`]) and reach the driver through [`Self::apply_menu_key`].
    pub fn render_menu(
        &self,
        tab: crate::asset_menu::Tab,
        rows: Vec<crate::asset_menu::MenuRow>,
        counts: Vec<(crate::asset_menu::Tab, usize)>,
    ) {
        *self.menu_counts.lock().unwrap() = counts;
        *self.pending_menu.lock().unwrap() = Some(crate::asset_menu::AssetMenu::new(tab, rows));
        self.draw();
    }

    /// Swap the open menu onto `tab` with that tab's freshly resolved `rows`, leaving it open.
    ///
    /// `counts` is refreshed here too: an MCP reconnect or disable changes a count the header
    /// prints, so a set-tab that kept the old summary would report the state before the action.
    pub fn menu_set_tab(
        &self,
        tab: crate::asset_menu::Tab,
        rows: Vec<crate::asset_menu::MenuRow>,
        counts: Vec<(crate::asset_menu::Tab, usize)>,
    ) {
        *self.menu_counts.lock().unwrap() = counts;
        if let Some(menu) = self.pending_menu.lock().unwrap().as_mut() {
            menu.set_tab(tab, rows);
        }
        self.draw();
    }

    /// Close the open listings menu and redraw.
    pub fn clear_menu(&self) {
        *self.pending_menu.lock().unwrap() = None;
        self.draw();
    }

    /// Apply a key to the open listings menu (#847).
    ///
    /// The raw key is read here for the same reason [`Self::apply_session_key`] reads it: the
    /// grammar is wider than the dialog map (tabs, filter, the MCP action chords), and the whole
    /// grammar lives on the menu so it is unit-tested without a terminal. This method is the UI
    /// half — it redraws and closes.
    ///
    /// Returns the [`crate::asset_menu::MenuAction`] the driver must perform, or `None` for a key
    /// that only moved the cursor or typed into the filter.
    pub fn apply_menu_key(&self, key: crate::Key) -> Option<crate::asset_menu::MenuAction> {
        use crate::asset_menu::MenuAction;
        let mut pending = self.pending_menu.lock().unwrap();
        let menu = pending.as_mut()?;
        // A key the menu does not use still repaints: it may have moved the cursor or typed into
        // the filter, and both are visible. Only an unknown key on a menu-less surface is a no-op,
        // and `?` above has already handled that.
        let action = menu.handle_key(key);
        // A tab switch leaves the menu OPEN: the driver refills it and calls `menu_set_tab`.
        if matches!(action, Some(MenuAction::Close)) {
            *pending = None;
        }
        drop(pending);
        self.draw();
        action
    }

    /// The menu's frame lines, for the renderer. Empty when no menu is open.
    fn menu_lines(&self, width: usize) -> Option<Vec<crate::asset_menu::MenuLine>> {
        let counts = self.menu_counts.lock().unwrap().clone();
        let menu = self.pending_menu.lock().unwrap();
        menu.as_ref().map(|m| m.lines(width, &counts))
    }

    /// #507: rewrite the information header's **model** segment after a mid-session switch.
    ///
    /// The header is `jack · <model> · <cwd> · <branch>` (#190). Only the model segment changes;
    /// the cwd/branch the runner captured at launch are left byte-identical, so the status line
    /// stays the session's own and cannot drift.
    pub fn set_model(&self, model: &str) {
        // #738: the `irc` status bar names the model in its own `[<model>]` field. Recorded here
        // so the one place that knows a model was set is the one place that updates both.
        *self.model.lock().unwrap() = model.to_string();
        let mut header = self.header.lock().unwrap();
        let mut parts: Vec<String> = header.split(" \u{b7} ").map(str::to_string).collect();
        if parts.len() >= 2 {
            parts[1] = model.to_string();
        } else {
            parts = vec!["jack".to_string(), model.to_string()];
        }
        *header = parts.join(" \u{b7} ");
        drop(header);
        self.draw();
    }

    /// #685: show the newest notice that landed while a turn is RUNNING, on the status row.
    ///
    /// A background report used to become a pane row only after its turn had ended
    /// (`crates/jack-cli/src/interactive.rs:3101`, emitted once the turn's requests completed), so
    /// a monitor that finished mid-turn looked silent for the whole turn. This is the live surface
    /// the issue asks for: the same dim, shortened text, drawn where the operator is already
    /// looking, and cleared by `TurnFinished` so it never outlives its turn.
    ///
    /// Presentation only: the caller reads a COPY of the report queue, so what the model is folded
    /// and when is untouched.
    pub fn set_live_notice(&self, message: Option<&str>) {
        let shortened = message.map(crate::notice::shorten);
        {
            let mut slot = self.live_notice.lock().unwrap();
            if *slot == shortened {
                return;
            }
            *slot = shortened;
        }
        // #835: a NEW message starts at its head, not at the offset the old one had reached.
        self.marquee_frame.store(0, Ordering::Relaxed);
        self.draw();
    }

    /// #299 part C: the update reminder — a notice that survives the turn that set it.
    ///
    /// Unlike [`Self::set_live_notice`], `TurnFinished` does not clear this: "an update is
    /// available" is a fact about the install, not about the running turn, and it should still be
    /// on screen when the turn ends. Shortened and marqueed by the same rules as a live notice, so
    /// a narrow bar clips it the same way rather than pushing the row past the edge.
    pub fn set_ambient_notice(&self, message: Option<&str>) {
        let shortened = message.map(crate::notice::shorten);
        {
            let mut slot = self.ambient_notice.lock().unwrap();
            if *slot == shortened {
                return;
            }
            *slot = shortened;
        }
        self.marquee_frame.store(0, Ordering::Relaxed);
        self.draw();
    }

    /// #835: one marquee frame — advance the animation and repaint. A no-op when the notice fits,
    /// so the caller can keep one timer and never measure the bar itself.
    ///
    /// The notice is measured at its OWN length against the caller's `width`; an over-long one
    /// always overflows at any width worth animating, so the launch's timer is the only thing that
    /// has to know the difference.
    pub fn marquee_tick(&self) {
        self.marquee_frame.fetch_add(1, Ordering::Relaxed);
        self.draw();
    }

    /// #835: is the live notice wider than `width` — i.e. would a marquee scroll at all?
    #[must_use]
    pub fn marquee_overflows(&self, width: usize) -> bool {
        self.live_notice
            .lock()
            .unwrap()
            .as_ref()
            .is_some_and(|n| n.chars().count() > width)
    }

    /// #835: the window a notice is scrolled through, in cells — the same figure `identity_spans`
    /// slices by, so the decision to run the timer and the slice it would draw can never disagree.
    ///
    /// Mirrors that arithmetic rather than approximating it: the message's floor is half the bar,
    /// and the two `…` marks are spent out of the window.
    fn marquee_slice_width(&self) -> usize {
        let bar = self.pane_width() as usize;
        let floor = (bar / 2).max(MARQUEE_MIN_COLUMNS);
        bar.min(floor.max(MARQUEE_MIN_COLUMNS + 2))
            .saturating_sub(2)
    }

    /// #835: would the marquee move on the CURRENT frame — the one predicate the activity timer
    /// reads, so nothing has to keep a clock running for a footer that is not scrolling.
    ///
    /// False on every reason to hold still: no notice, a notice that fits, reduced motion (the
    /// spinner is `static`, so animating the footer would be the only motion left on screen), a
    /// half-typed composer (point 2 — input must never be repainted under the operator's cursor),
    /// an open dialog or panel (they own the frame; the row is not what the eye is on), and the
    /// launch splash (its own animation is already running).
    #[must_use]
    pub fn marquee_scrolls(&self) -> bool {
        if self.splash_animating.load(Ordering::Relaxed) || self.modal_open() {
            return false;
        }
        if *self.task_list_open.lock().unwrap() || *self.background_list_open.lock().unwrap() {
            return false;
        }
        if !self.composer_text().is_empty() {
            return false;
        }
        if crate::status::Spinner::from_env().is_static() {
            return false;
        }
        let width = self.marquee_slice_width();
        width > 2
            && self
                .live_notice
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|n| n.chars().count() > width)
    }

    /// #835: advance one marquee frame WITHOUT repainting, for a driver that already owes a frame
    /// this pass (the turn loop's own ticker). [`Self::marquee_tick`] is the standalone form used
    /// where the caller has no other reason to draw.
    pub fn marquee_advance(&self) {
        self.marquee_frame.fetch_add(1, Ordering::Relaxed);
    }

    /// #798 item 3: the session-start memory verdict, shown in the banner facts.
    ///
    /// A plain setter rather than a [`crate::UiEvent`] variant, for the reason [`Self::set_live_notice`]
    /// is one: the value is only known once the deferred startup pass has finished, and that pass runs
    /// on its own thread (`startup_overlap`). The `reconcile_judge` that measures the verdict runs
    /// INSIDE it, so an event emitted from the caller loses the race and reads empty slots; this is
    /// called from the thread that finished the pass, after the join.
    ///
    /// `None` on a healthy judge, so a good session's banner is byte-identical without it.
    pub fn set_memory_health(&self, line: Option<String>) {
        {
            let mut slot = self.memory_health.lock().unwrap();
            if *slot == line {
                return;
            }
            *slot = line;
        }
        self.draw();
    }

    /// #745: erase the whole terminal and repaint the frame from scratch.
    ///
    /// This is the `ctrl+l` action's renderer half, and the repair path for a screen a foreign
    /// writer has painted over. `Terminal::clear` is the same call the constructor makes for its
    /// first frame: it drops ratatui's previous buffer, so the next `draw` emits every cell
    /// instead of diffing against a buffer that still believes the old content is on screen. A
    /// stray write — a tool that opened `/dev/tty`, a child that echoed an escape sequence, a
    /// notice printed while the TUI owned the display (#746) — therefore cannot survive it.
    ///
    /// The paint is NOT skipped when the frame looks unchanged: the whole point is that what is on
    /// the terminal and what the renderer believes are on the terminal have diverged, and only a
    /// full repaint reconciles them.
    pub fn redraw_screen(&self) {
        {
            let mut terminal = self.terminal.lock().unwrap();
            let _ = terminal.clear();
        }
        self.draw();
    }

    /// Apply a key from the observed map (spec §6) to the open permission dialog (#77 → #75).
    ///
    /// Returns the `PermissionDecision` when the key resolves the dialog (confirm/cancel),
    /// `None` when the key is a non-terminal dialog intent (`Tab` amend, `ctrl+e` explain) or no
    /// dialog is open. On a decision the dialog is cleared and the frame redrawn.
    pub fn apply_dialog_key(&self, key: crate::Key) -> Option<PermissionDecision> {
        use crate::DialogKey;
        let intent = self.keymap.lock().unwrap().dialog(key)?;

        // Move the `❯` cursor without resolving: shift+tab selects the allow-always option.
        if intent == DialogKey::AllowAlways {
            *self.dialog_selected.lock().unwrap() = 2;
            self.draw();
            return None;
        }
        if matches!(intent, DialogKey::Amend | DialogKey::Explain) {
            return None; // side-effect intents; not further observed
        }

        let selected = *self.dialog_selected.lock().unwrap();
        let mut pending = self.pending_dialog.lock().unwrap();
        let dialog = pending.as_ref()?;
        let decision = match intent {
            DialogKey::Cancel => PermissionDecision::Deny { feedback: None },
            DialogKey::Confirm => dialog.resolve(selected),
            _ => unreachable!("handled above"),
        };
        *pending = None;
        drop(pending);
        self.draw();
        Some(decision)
    }

    /// Append a fresh plain line.
    fn push_line(&self, line: impl Into<String>) {
        // #295/U8: the fold table is written under the SAME guard as the rows, so a reader can
        // never find the two tables out of step.
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        t.push(Line::from(line.into()));
        // A row nobody folded is its own logical line.
        fr.push(FoldKind::Line);
        drop(fr);
        drop(t);
        self.bump_transcript_append();
    }

    /// Append a styled line.
    fn push_styled(&self, spans: Vec<Span<'static>>) {
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        t.push(Line::from(spans));
        fr.push(FoldKind::Line);
        drop(fr);
        drop(t);
        self.bump_transcript_append();
    }

    /// #685: a notice is a report **about** the session, never part of the answer.
    ///
    /// Every notice used to land as `[note] <message>` verbatim — a full transcript row, in the
    /// same ink as the reply, carrying absolute paths and raw uuids. A busy session's monitors and
    /// children then outnumbered the conversation. Here the message is short
    /// ([`crate::notice::shorten`]) and DIMMED, so it can never be read as Jack's own words, and a
    /// source that keeps reporting collapses onto ONE row that counts instead of one row each
    /// ([`crate::notice::grouped_line`]).
    ///
    /// This is presentation only. The event's `message` is what the model and the `-p`/stream-json
    /// sinks receive, so redaction happens here in the renderer and never in an emitter.
    ///
    /// Synchronous on purpose: the key reader is a plain thread with no async context, so it
    /// reaches the pane through here rather than through `Ui::emit` (#178).
    pub fn push_notice(&self, message: &str) {
        let theme = self.theme.lock().unwrap().clone();
        let color = theme.resolve(Token::DimDetail);
        // #738: the `irc` theme draws a notice as `-!- text`, the classic client's server-message
        // shape, so a background report is not mistaken for either a nick line or a tool call.
        let irc = theme.is_irc();
        let short = crate::notice::shorten(message);
        // #771: on a two-line bar the newest notice ALSO rides the context line, so a background
        // report is readable without scrolling the transcript to it. Recorded before the grouping
        // below, so a notice that collapses onto an existing row still refreshes the bar.
        self.record_bar_notice(&short);
        let key = crate::notice::source_key(message);
        // A model-call retry is a progress indicator, not a fact: attempt k REPLACES attempt k-1
        // in place. Every other notice is a distinct thing that happened.
        let retry = crate::notice::is_retry(message);
        let mut group = self.notice_group.lock().unwrap();
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        // A stored group is live only while its row is still the LAST row AND still carries the
        // text we wrote. `splice_block` shifts rows when a tool card or reasoning block collapses,
        // so the stored index alone is not evidence the row is still ours — and rewriting a
        // stranger's row would be worse than the duplication this fixes.
        let live = match group.as_ref() {
            Some(g) => {
                t.len() == g.row + 1
                    && t.get(g.row).is_some_and(|row| {
                        row.spans
                            .iter()
                            .map(|s| s.content.as_ref())
                            .collect::<String>()
                            == g.shown
                    })
            }
            None => false,
        };
        // Two notices share the row they rewrite when BOTH are retry steps, or when both name the
        // same visage — a labelled source. An unlabelled one-off never joins a group, so a child's
        // start and its finish keep the separate rows the issue asks for.
        let joins = match group.as_ref() {
            Some(g) if live && retry && g.retry => true,
            Some(g) if live && !retry && !g.retry => match (&g.key, &key) {
                (Some(have), Some(want)) => have == want,
                _ => false,
            },
            _ => false,
        };
        if joins {
            let g = group.as_mut().unwrap();
            let shown = if retry {
                note_text(irc, &short)
            } else {
                g.count += 1;
                crate::notice::grouped_line(g.key.as_deref().unwrap_or_default(), g.count)
            };
            t[g.row] = Line::from(Span::styled(shown.clone(), Style::default().fg(color)));
            g.shown = shown;
            g.retry = retry;
            let row = g.row;
            drop(fr);
            drop(t);
            drop(group);
            // An in-place rewrite adds and removes no rows, so the heights BEFORE this row still
            // hold and only the suffix from it must re-wrap.
            self.bump_transcript_from(row);
            self.record_notice_detail(row, 1, message);
            return;
        }
        let row = t.len();
        let shown = note_text(irc, &short);
        t.push(Line::from(Span::styled(
            shown.clone(),
            Style::default().fg(color),
        )));
        // A notice is one logical line whatever its length; the pane wraps it, not the transcript.
        fr.push(FoldKind::Line);
        *group = Some(NoticeGroup {
            row,
            key,
            retry,
            shown,
            count: 1,
        });
        drop(fr);
        drop(t);
        drop(group);
        self.record_notice_detail(row, 1, message);
        self.bump_transcript_append();
    }

    /// #685: keep a notice row's FULL message for the full-detail view, replacing any detail
    /// already recorded for that row (a grouped or retried notice rewrites its own row).
    fn record_notice_detail(&self, row: usize, len: usize, message: &str) {
        let mut notes = self.notice_blocks.lock().unwrap();
        if let Some(block) = notes.iter_mut().find(|b| b.start == row) {
            block.len = len;
            block.full = message.to_string();
            return;
        }
        notes.push(NoticeBlock {
            start: row,
            len,
            full: message.to_string(),
        });
    }

    /// #757: append a BLOCK notice -- one row per source line, indentation preserved, no grouping.
    ///
    /// The rows are stored exactly as [`crate::notice::shorten_lines`] returns them, so a help
    /// table's columns survive: the `-!- ` (or `[note] `) prefix is added to every row and the
    /// source's own leading spaces stay, which is what keeps continuation lines aligned under the
    /// first. The FULL text is recorded for the detail view keyed to all the rows it occupies, so
    /// expanding it restores the block rather than one welded paragraph.
    fn push_notice_block(&self, irc: bool, color: Color, message: &str) {
        let lines = crate::notice::shorten_lines(message);
        let mut group = self.notice_group.lock().unwrap();
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        let start = t.len();
        for line in &lines {
            t.push(Line::from(Span::styled(
                note_text(irc, line),
                Style::default().fg(color),
            )));
            fr.push(FoldKind::Line);
        }
        // A block ends any live group: its last row is not a row a later notice may rewrite.
        *group = None;
        drop(fr);
        drop(t);
        drop(group);
        self.record_notice_detail(start, lines.len().max(1), message);
        self.bump_transcript_append();
    }

    /// #771: the frame budget a tip stays on the second line before it is retired.
    ///
    /// A frame budget (not a wall clock) so a pinned capture shows the tip deterministically, and
    /// long enough that the tip is nowhere near the next frame: the bar redraws only on activity,
    /// so an idle session is what actually holds it on screen. At 12 the tip is visible to an
    /// operator and never touches a second one.
    const TIP_HOLD_FRAMES: u8 = 12;

    /// #771: how many notices the second line keeps before the oldest rolls off. The bar is one
    /// row, so anything past the first few is clipped by the fitter anyway; the cap just stops the
    /// list growing without bound in a long session.
    const BAR_NOTICE_CAP: usize = 8;

    /// #771: the fewest cells a SET status keeps before an identity field gives way. The status is
    /// the row's only free-form cell and the one the operator reads for *why*; a lone `…` says the
    /// notice was cut but not what it said, and a field pushing the whole notice off the bar is the
    /// very defect the fitter exists to stop. Past this budget a field is shed WHOLE instead, so
    /// the cut always lands in the notice and never behind it.
    const STATUS_FLOOR: usize = 24;

    /// #771: move the one-time tip cursor. Settle a tip whose hold expired into
    /// [`Self::tips_shown`], then raise the next unshown one.
    fn advance_tip(&self) {
        if self.status_lines() < 2 {
            return;
        }
        let mut slot = self.tip_slot.lock().unwrap();
        if let Some((id, text, left)) = *slot {
            if left > 0 {
                *slot = Some((id, text, left - 1));
                return;
            }
            // Hold spent: retire the id so the next frame raises the one after it.
            let mut shown = self.tips_shown.lock().unwrap();
            if !shown.iter().any(|seen| seen == id) {
                shown.push(id.to_string());
            }
        }
        // Read the settled ledger and pick the next unshown tip. Taken as a clone rather than held
        // across the borrow so `next_tip` sees the id just retired above.
        let shown = self.tips_shown.lock().unwrap().clone();
        *slot = crate::status::next_tip(&shown).map(|(id, text)| (id, text, Self::TIP_HOLD_FRAMES));
    }

    /// #771: the context line — the keymap's own hints, then a one-time tip, then any notices,
    /// fitted to `width`, or `None` when it is genuinely empty so the row is not painted.
    ///
    /// The hints are the line's backbone and come from the LIVE keymap
    /// ([`crate::keymap::Keymap::context_hints`]), so a rebound key advertises its new chord and an
    /// unbound action drops out — nothing here is hardcoded. The hints lead because they are the
    /// standing answer to "what can I press"; the tip sits right behind them so a burst of notices
    /// can never bury the one-time copy, and notices sit last as the transient tail. Assembly is
    /// [`crate::status::context_entries`], the same one a unit pins.
    ///
    /// The entries are joined ONCE and that one string is fitted and drawn — the #617 rule at the
    /// line level: the string measured is the string drawn.
    fn context_line(&self, width: usize) -> Option<String> {
        if width == 0 {
            return None;
        }
        let hints = self.keymap.lock().unwrap().context_hints();
        let tip = self.tip_slot.lock().unwrap().map(|(_, text, _)| text);
        let notices = self.notices.lock().unwrap().clone();
        let entries = crate::status::context_entries(&hints, tip, &notices);
        if entries.is_empty() {
            return None;
        }
        let joined = entries.join(" \u{b7} ");
        let line = fit_line(&joined, width);
        if line.trim().is_empty() {
            None
        } else {
            Some(line)
        }
    }

    /// #771: the identity line — the SAME precedence the single-line row uses (a stop label, then
    /// the `copied` ack, then the live/`starting…` row), fitted to `bar_width`. Line 2 carries
    /// context on a two-line bar, so the idle row's single-line key hints are dropped here and the
    /// two bars stay distinct.
    ///
    /// `mode`/`badge_here` mirror #295 U4: exactly one row always names the mode, so the line names
    /// it when the composer row had no room for its badge.
    ///
    /// `live_notice` is the mid-turn notice (#685) to sit dimmed and ahead of the rest, or `None`.
    /// It is folded in HERE rather than prepended by the caller after the fact, so the one `…`
    /// budget covers the whole line — done outside, a notice was pre-clipped to `width - 1` and the
    /// spans that followed it were then trimmed again, spending the width twice.
    // The arguments are the draw's own live state, all read once by the caller; bundling them into
    // a struct would add a type whose only purpose is to be destructured two lines later.
    #[allow(clippy::too_many_arguments)]
    fn identity_spans(
        &self,
        theme: &Theme,
        status: &str,
        working: Option<(u64, TurnMetrics)>,
        copy_hint: Option<String>,
        input_live: bool,
        live_notice: Option<String>,
        mode: &str,
        badge_here: bool,
        bar_width: u16,
        waiting_for_you: bool,
    ) -> Vec<Span<'static>> {
        if theme.is_irc() {
            // #738: the irc bar is a colour block with its own field set; its `status` already
            // rides the end of the row.
            //
            // #771: the fit lives INSIDE `irc_status_spans`, because the status must be fitted
            // against what the surviving fields leave. Fitting the whole row in one pass cut the
            // last span wherever the budget ran out, so a field that filled the row took the status
            // with it and the `…` landed on a bracket. The fields are still built first and are
            // higher priority — the status only claims `STATUS_FLOOR` cells before one gives way —
            // but the cut now always lands in the notice, which is the shape the issue promises.
            return self.irc_status_spans(theme, status, working, bar_width as usize);
        }
        let two_line = self.status_lines() >= 2;
        // The precedence the row has always had: a stop label, then the `copied` ack. A live notice
        // only exists while a turn runs, where neither of those is up.
        let head: Vec<Span<'static>> = if !status.is_empty() {
            vec![Span::styled(
                status.to_string(),
                Style::default().fg(theme.resolve(Token::StatusText)),
            )]
        } else if let Some(hint) = copy_hint {
            vec![Span::styled(
                hint,
                Style::default().fg(theme.resolve(Token::StatusText)),
            )]
        } else {
            Vec::new()
        };
        if !head.is_empty() {
            head
        } else {
            let monitors = *self.monitors.lock().unwrap();
            let background_tasks = *self.background_tasks.lock().unwrap();
            // #798: read once per frame and hand to both row arms, so the marker cannot appear on
            // one row shape and vanish on the other as a turn starts or ends.
            let memory_hold = self.memory_hold.lock().unwrap().clone();
            let monitor_labels: Vec<String> = self
                .monitor_rows
                .lock()
                .unwrap()
                .iter()
                .map(|row| row.label.clone())
                .collect();
            let row = match working {
                Some((turn, mut metrics)) => {
                    // A capture harness can pin the origin (#319): the spinner frame is
                    // `elapsed_ms / 120`, so the header pin alone would leave the frame
                    // wall-clock dependent. A test's per-instance pin wins over it (#437).
                    if let Some(started) = self.turn_started.lock().unwrap().as_ref() {
                        metrics.elapsed_ms = self
                            .elapsed_now()
                            .unwrap_or_else(|| started.elapsed().as_millis() as u64);
                    }
                    let interrupt = self.keymap.lock().unwrap().interrupt_hint();
                    let tool_running = *self.tools_in_flight.lock().unwrap() > 0;
                    Row::working(turn, metrics, interrupt.as_deref())
                        .with_tool_running(tool_running)
                        .with_pool_wait(self.pool_wait_on(), turn)
                        .with_waiting(self.waiting_on())
                        .with_memory_hold(memory_hold.as_deref())
                }
                None if !input_live => Row::starting(),
                None => {
                    // #771: on a two-line bar line 1 is identity only — every key hint (the task/bg
                    // chips included) has moved to line 2's `context_hints`, so repeating any of them
                    // here would say the same thing twice on one bar. The single-line shape keeps its
                    // exact historical chip set, and the `mode` chip below still rides line 1 either
                    // way because it is STATE, not a hint.
                    let chips = if two_line {
                        Vec::new()
                    } else {
                        self.one_line_chips()
                    };
                    let base = if two_line {
                        String::new()
                    } else {
                        self.keymap.lock().unwrap().composer_hints()
                    };
                    // #295 U4: when the composer had no room for its badge, this row names the mode
                    // instead — the one row that can always spare the words. Pushed as a chip so the
                    // fitter protects it: the mode is state, the hints are optional copy.
                    let mut chips = chips;
                    // #299 part C: the update reminder leads the chips — it is the one chip that
                    // asks for an action the operator can only take AFTER the session, so it must
                    // not be the one the fitter drops first.
                    if let Some(ambient) = self.ambient_notice.lock().unwrap().clone() {
                        chips.insert(0, ambient);
                    }
                    if !badge_here {
                        chips.push(mode.to_string());
                    }
                    // #617 rule, kept: build the row carrying the suffix ONCE and measure THAT, so a
                    // reservation can never under-count the labels it is reserving for.
                    // #767: the `waiting for you` lead is on this row too, so it is part of
                    // what is measured here — reserving only the counts would push the hint text
                    // under the lead and clip the hints the row exists to show.
                    let suffix = Row::idle("")
                        .waiting_for_you(waiting_for_you)
                        .with_monitors(monitors)
                        .with_monitor_labels(monitor_labels.clone())
                        .with_background_tasks(background_tasks)
                        // #798: the hold marker is measured with the suffix for the same reason
                        // every other suffix part is — it is drawn on this row, and a reservation
                        // that skipped it would let the marker eat the hint text.
                        .with_memory_hold(memory_hold.as_deref());
                    let mut reserved: usize = suffix
                        .segments()
                        .iter()
                        .map(|s| s.text.chars().count())
                        .sum();
                    // #767: the row above is built with EMPTY hints, so it draws the lead alone;
                    // the row actually rendered carries hints and therefore also the ` · ` joiner
                    // between them — three columns the sum above never sees. That shortfall
                    // clipped the row's last characters (`1 background tas`). Reserved whether or
                    // not the hints end up drawn: when the footer fits to nothing the joiner is
                    // not drawn and the three columns are simply spare.
                    //
                    // #798: the lead is EITHER the hold marker (drawn first, ahead of everything)
                    // or `waiting for you`, and with the marker the joiner is still drawn whenever
                    // hints follow — so the three columns are owed in both cases, not only when
                    // the operator is the next actor.
                    if waiting_for_you || memory_hold.is_some() {
                        reserved += " · ".chars().count();
                    }
                    let width = (bar_width as usize).saturating_sub(reserved);
                    let fitted = fit_footer(&base, &chips, width);
                    if fitted.is_empty() && !suffix.segments().is_empty() {
                        // Nothing but the suffix: draw it alone, skipping the leading ` · ` a
                        // separator would otherwise leave orphaned at the row's start.
                        suffix
                    } else {
                        Row::idle(&fitted).waiting_for_you(waiting_for_you)
                    }
                }
            };
            let mut spans = row_spans(
                &row.with_monitors(monitors)
                    .with_monitor_labels(monitor_labels)
                    .with_background_tasks(background_tasks)
                    // #798: set on the finished row as well, so the `Row::idle(&fitted)` branch
                    // (which rebuilds the row from the fitted hints and drops every suffix field)
                    // still carries the marker. The setter is idempotent, so the rows that already
                    // carry it are unaffected.
                    .with_memory_hold(memory_hold.as_deref()),
                theme,
            );
            // #685, kept: a notice that landed MID-TURN rides the live row, dimmed and ahead of the
            // spinner. Folded in HERE rather than prepended by the caller afterwards, so the single
            // `…` budget below covers it too — done outside, it was clipped to `width - 1` first and
            // the spans after it were then trimmed again, spending the width twice.
            // #835: an overflowing notice SCROLLS rather than being cut at the edge. It owns the
            // row for as long as it is up — the marquee only runs while a turn is live and the
            // notice is cleared by `TurnFinished` — because a window over the notice alone is the
            // only slice that is guaranteed to reach the tail the operator cannot currently read.
            if let Some(note) = live_notice {
                // #835 issue point 3: only the MESSAGE scrolls. The row's own leading context —
                // the spinner, verb and elapsed, which `theme.resolve(Token::DimDetail)` does not
                // own — is held FIXED by reserving its width, so an operator watching a long
                // notice still sees the turn is alive and how long it has run. With nothing
                // trailing there is nothing to reserve and the notice takes the whole row.
                // The message is never starved: on a narrow bar a working row's lead is nearly
                // the whole width, and reserving all of it leaves a window too small to scroll (so
                // the plain clip below wins and the tail is lost again). Half the bar is the
                // message's floor; the lead keeps the rest only up to that point, and whatever is
                // left of it is clipped off the END by ratatui, which is the least useful end.
                let lead: usize = if note.chars().count() > bar_width as usize {
                    spans.iter().map(|s| s.content.chars().count() + 3).sum()
                } else {
                    0
                };
                let floor = (bar_width as usize / 2).max(MARQUEE_MIN_COLUMNS);
                // The window is narrowed by the two `…` marks as well as by the lead: the marks are
                // spent out of the slice's own budget below (they are appended, never fitted), so a
                // window that did not pay for them overshot the row and ratatui then truncated its
                // END — cutting the lead the previous version reserved, and the tail word with it.
                let width = (bar_width as usize).min(floor.max(MARQUEE_MIN_COLUMNS + 2));
                let trailing = lead.min((bar_width as usize).saturating_sub(width + 3));
                let slice_width = width.saturating_sub(2);
                if note.chars().count() > slice_width && slice_width > 2 {
                    let (slice, head, tail) = marquee_window(
                        &note,
                        slice_width,
                        self.marquee_frame.load(Ordering::Relaxed),
                    );
                    let mut cut: Vec<Span<'static>> = Vec::with_capacity(spans.len() + 4);
                    if head {
                        cut.push(Span::styled(
                            "\u{2026}".to_string(),
                            Style::default().fg(theme.resolve(Token::DimDetail)),
                        ));
                    }
                    cut.push(Span::styled(
                        slice
                            .trim_start_matches('\u{2026}')
                            .trim_end_matches('\u{2026}')
                            .to_string(),
                        Style::default().fg(theme.resolve(Token::DimDetail)),
                    ));
                    if tail {
                        cut.push(Span::styled(
                            "\u{2026}".to_string(),
                            Style::default().fg(theme.resolve(Token::DimDetail)),
                        ));
                    }
                    if trailing > 0 && !spans.is_empty() {
                        cut.push(Span::styled(
                            " \u{b7} ".to_string(),
                            Style::default().fg(theme.resolve(Token::DimDetail)),
                        ));
                        cut.extend(spans);
                    }
                    return cut;
                }
                let mut merged = vec![Span::styled(
                    format!("{note} \u{b7} "),
                    Style::default().fg(theme.resolve(Token::DimDetail)),
                )];
                merged.extend(spans);
                spans = merged;
            }
            // #771: line 1 must ALWAYS fit. Measure the finished spans — the row actually drawn, the
            // #617 lesson — and trim them here. Single-line keeps ratatui's own edge clip so no
            // existing frame moves; only the two-line bar adds the `…` that marks the cut.
            fit_spans(spans, bar_width as usize, two_line)
        }
    }

    /// #771: the chip set the single-line idle footer has always drawn (tasks/bg/mode).
    fn one_line_chips(&self) -> Vec<String> {
        let mut chips: Vec<String> = Vec::new();
        if self.task_count() > 0 {
            let bound = self
                .keymap
                .lock()
                .unwrap()
                .composer_binding(ComposerKey::ToggleTaskList);
            if let Some(key) = bound {
                chips.push(format!("{} tasks", key.label()));
            }
        }
        if self.background_task_count() > 0 {
            let bound = self
                .keymap
                .lock()
                .unwrap()
                .composer_binding(ComposerKey::ToggleBackgroundTasks);
            if let Some(key) = bound {
                chips.push(format!("{} bg", key.label()));
            }
        }
        chips
    }

    /// [`decorate_row`] stretches it to the pane width on every draw, so the line never depends on
    /// a width captured when the turn was typed.
    fn push_exchange_rule(&self) {
        let style = Style::default().fg(self.theme.lock().unwrap().resolve(Token::Rule));
        self.push_styled(vec![Span::styled(EXCHANGE_RULE, style)]);
    }

    /// Invalidate the wrapped-height cache after a transcript edit (T-20/T-22).
    ///
    /// #478: the conservative form — it discards the whole cached table. Use
    /// [`TuiUi::bump_transcript_from`] when the edit is known to have left the leading lines alone
    /// and [`TuiUi::bump_transcript_append`] for a pure append, so a streaming frame re-wraps only
    /// the suffix instead of the history.
    fn bump_transcript(&self) {
        *self.transcript_version.lock().unwrap() += 1;
        self.heights_valid.lock().unwrap().1 = 0;
    }

    /// #738: the `irc` status bar, as spans.
    ///
    /// `[hh:mm] [<nick>(+jack)] [<session>·<short id>] [<model>] [Lag N] [run: by kind]` — the field
    /// set the operator's mockup pins. Every field is optional except the clock and the member pair,
    /// and an absent one is **omitted** rather than drawn empty: a `[]` would read as a broken bar,
    /// and the `Lag`/`Act` fields specifically must not claim a measurement or an activity that does
    /// not exist. A set `status` (a stop label, an error) is appended after the fields so the theme
    /// can never swallow it.
    ///
    /// #772 §3: `Act` is not a bare total. It breaks down what the activity panel lists — tools in
    /// flight, sub-agents, background shells, armed monitors — and only names the kinds that are
    /// actually running, so the bar answers *what* is running and never draws a `0 sh`.
    ///
    /// Called only when the active theme is `irc`; the default row is untouched.
    ///
    /// #771: `width` is the row's own, and the fit happens **here** rather than on the finished
    /// row. A set status reserves [`Self::STATUS_FLOOR`] cells first — the fields are earlier in
    /// the vector and keep priority, but they are shed WHOLE once they would leave the notice
    /// below the floor — and the notice is then cut to what is left, with the `…` on its own last
    /// visible cell. Cutting the whole row in one pass instead put the `…` on whichever span the
    /// budget happened to run out in, so a long-enough field dropped the status outright and read
    /// as a cut *field* rather than a cut status.
    fn irc_status_spans(
        &self,
        theme: &Theme,
        status: &str,
        working: Option<(u64, TurnMetrics)>,
        width: usize,
    ) -> Vec<Span<'static>> {
        let clock = header_clock(
            std::env::var(CLOCK_ENV).ok().as_deref(),
            *self.clock_zone.lock().unwrap(),
        );
        let text_style = Style::default().fg(theme.resolve(Token::StatusBarBracket));
        let field_style = Style::default().fg(theme.resolve(Token::StatusText));
        // #771: fields are collected as WHOLE groups (`[`, text, `]`, separator space) so a field
        // that cannot fit is shed entire rather than left as a dangling `[run: 1 ag` — the
        // dead-advertisement class a half field belongs to.
        let mut fields: Vec<Vec<Span<'static>>> = Vec::new();
        let field_group = |text: &str, style: Style| -> Vec<Span<'static>> {
            vec![
                Span::styled("[", text_style),
                Span::styled(text.to_string(), style),
                Span::styled("]", text_style),
                Span::raw(" "),
            ]
        };
        // The clock is the first field, bracketed like the rest and in the grey stamp hue.
        fields.push(field_group(
            &crate::irc::hhmm(&clock),
            Style::default().fg(theme.resolve(Token::Timestamp)),
        ));
        fields.push(field_group(
            &crate::irc::members_field(&self.nick.lock().unwrap()),
            field_style,
        ));
        let label = self.session_label.lock().unwrap().clone();
        if !label.is_empty() {
            fields.push(field_group(&label, field_style));
        }
        let model = self.model.lock().unwrap().clone();
        if !model.is_empty() {
            fields.push(field_group(&crate::irc::model_field(&model), field_style));
        }
        // #754: the live turn state. Without this the bar showed only `[Lag]`/`[Act]`, and `Act`
        // exists only while a TOOL runs — so a long model call painted an idle screen and the
        // operator could not tell whether anything was happening.
        //
        // The verb and the reveal rules are the default row's, not a second copy: `spinner_verb`
        // is stable per turn (T-32), `TOOL_VERB` renames it while a tool call is in flight (#437),
        // and the elapsed/token columns stay absent until `ELAPSED_REVEAL_MS` so a quick turn does
        // not flicker the bar. No turn in flight draws NO field, leaving an idle bar byte-identical
        // to #738's.
        if let Some((turn, mut metrics)) = working {
            let tool_running = *self.tools_in_flight.lock().unwrap() > 0;
            let verb = if tool_running {
                crate::status::TOOL_VERB
            } else {
                crate::status::spinner_verb(turn)
            };
            // The clock must be re-read HERE, per frame: `working`'s copy is stamped at submit and
            // its `elapsed_ms` stays 0 for the life of the turn. The default row recomputes it on
            // every render for exactly this reason (`turn_elapsed_ms`), and a bar that trusted the
            // stored value would paint a frozen spinner and never reach the reveal threshold — the
            // very "is anything happening?" the #754 report is about.
            metrics.elapsed_ms = self.turn_elapsed_ms();
            if let Some(text) = crate::irc::activity_field(
                verb,
                metrics.elapsed_ms,
                metrics.input_tokens,
                metrics.output_tokens,
                metrics.is_stalled() && !tool_running,
            ) {
                fields.push(field_group(&text, field_style));
            }
        }
        // Lag: the live turn's own latency when it has one, else the last one observed.
        let live_lag = working.and_then(|(_, m)| m.time_to_first_token_ms);
        let lag = live_lag.or(*self.last_lag_ms.lock().unwrap());
        if let Some(text) = crate::irc::lag_field(lag) {
            fields.push(field_group(&text, field_style));
        }
        // Act: everything running right now, broken down by kind (#772 §3) — the turn's own calls
        // in flight, live sub-agents, background shells and armed monitors. Each count is read from
        // the structure that already holds it, so the bar and the activity panel cannot disagree
        // about what is running; a kind with nothing live is left out.
        let acts = (
            *self.tools_in_flight.lock().unwrap(),
            self.agent_rows
                .lock()
                .unwrap()
                .iter()
                .filter(|a| a.finished.is_none() && !a.settled)
                .count(),
            self.background_rows
                .lock()
                .unwrap()
                .iter()
                .filter(|row| row.kind == crate::KIND_SHELL)
                .count(),
            // #330: the LIVE monitor count, not `monitor_rows.len()`. The row list deliberately keeps
            // finished watches so the panel can still name them until they are cleared, so counting
            // it drew watches that had long ended — an operator read "28 mon" on a session holding
            // none. `monitors` is the sink's own live figure, published on the same event, so the
            // bar and the panel cannot disagree about what is running.
            *self.monitors.lock().unwrap(),
            *self.schedules.lock().unwrap(),
        );
        // #913: the key that opens the panel is named on this cell while work runs. The row that
        // says something is running is the one place the operator looks when they cannot find it,
        // and it named no key. Read from the live keymap, so a rebind renames it and an unbound
        // action drops it (T-50) — the idle `tasks` chip already works this way.
        let open_key = self
            .keymap
            .lock()
            .unwrap()
            .composer_binding(crate::keymap::ComposerKey::ToggleBackgroundTasks)
            .map(|key| key.label());
        // #133: dots inside the chip while a shell or a sub-agent actually runs — including while
        // the main turn is idle, which is when a static bar reads as "nothing is happening". A
        // waiting monitor alone does not animate: a watch can live for hours, so a chip that never
        // stops says nothing. The clock is the TURN's when one runs, so the two spinners step
        // together, and the chip's own since the submit when no turn does. `None` with nothing
        // animating leaves the chip byte-identical to #913's, so an idle bar costs no frames.
        let anim = if acts.1 > 0 || acts.2 > 0 {
            Some(self.chip_anim_ms(working.is_some()))
        } else {
            // Nothing animating: drop the clock, so when a shell starts later the dots begin at
            // frame one instead of picking up wherever an earlier, unrelated burst left off.
            *self.chip_anim_since.lock().unwrap() = None;
            None
        };
        if let Some(text) = crate::irc::act_field(
            acts.0,
            acts.1,
            acts.2,
            acts.3,
            acts.4,
            open_key.as_deref(),
            anim,
        ) {
            fields.push(field_group(&text, field_style));
        }
        // #754: how to stop the turn, drawn only WHILE one runs — advertising an interrupt key on an
        // idle bar is the dead-key class #145/T-50 bans. The key comes from the live keymap, so a
        // rebind renames it and an unbound interrupt drops the hint instead of naming a dead key.
        // Bracketed like every other cell on this bar, but in the hint token: it is advice, not a
        // measurement, and reads as such next to `[Lag]`.
        //
        // Built BEFORE the fit and pushed LAST among the fields, so it keeps the fields' priority:
        // it is shed only after the identity fields, and never in place of the status.
        if working.is_some() {
            if let Some(hint) = self.keymap.lock().unwrap().interrupt_hint() {
                fields.push(vec![
                    Span::styled("[", text_style),
                    Span::styled(hint, Style::default().fg(theme.resolve(Token::Hint))),
                    Span::styled("]", text_style),
                ]);
            }
        }

        // #771: fit the fields to what the status leaves. The clock and the member pair are the
        // row's identity anchors and are never shed — the same two gate148 pins — so only the
        // fields AFTER them are fitted. With no status (idle, or a working row whose own state is
        // all on this row) they take the whole width; a field that does not fit is shed whole and
        // the tail marks the cut.
        let budget = if status.is_empty() {
            width
        } else {
            width.saturating_sub(Self::STATUS_FLOOR)
        };
        let mut used = 0usize;
        let mut shed = false;
        let mut spans: Vec<Span<'static>> = Vec::new();
        for (i, group) in fields.into_iter().enumerate() {
            let len: usize = group.iter().map(|s| s.content.chars().count()).sum();
            let mandatory = i < 2;
            if mandatory || (!shed && used + len <= budget) {
                used += len;
                spans.extend(group);
            } else {
                shed = true;
            }
        }

        if status.is_empty() {
            if shed {
                cut_mark(&mut spans);
            }
            return spans;
        }

        // The separator between the last surviving field and the notice. Dropped when nothing
        // survived (the row cannot open with a space) and when the field already carries one (its
        // own trailing separator), so the notice never starts two cells in.
        let spaced = spans.last().is_some_and(|s| s.content.ends_with(' '));
        if !spans.is_empty() && !spaced {
            spans.push(Span::raw(" "));
        }
        // The notice keeps `STATUS_FLOOR` cells at least. When even that is not there the fields
        // above were already shed to honour it, so what remains is the floor itself.
        let room = width.saturating_sub(used + usize::from(!spans.is_empty() && !spaced));
        let notice = fit_chars(status, room);
        if notice.is_empty() {
            // No cell left for even the `…`: the mandatory fields alone fill the row, so a bare
            // separator would be the last thing drawn.
            if !spaced {
                spans.pop();
            }
        } else {
            spans.push(Span::styled(
                notice,
                Style::default().fg(theme.resolve(Token::StatusText)),
            ));
        }
        spans
    }

    /// The operator's own turn as a transcript block: the exchange rule, then the prompt and its
    /// continuation rows. Extracted (#891) so the queued-prompt fallback in
    /// [`TuiUi::promote_queued_row`]'s caller draws exactly the same block a normal turn does.
    fn push_user_turn(&self, text: &str) {
        // #809: a message in the transcript is what the art yields to — the operator's own
        // turn here, a replayed one via `begin_replay`. Either way the full picture is gone
        // and the one-row mark takes its place.
        self.yield_splash();
        self.seal_thinking_block();
        // #319: the user's turn is a typed command — a rule opens the exchange, then the
        // shell prompt and the operator's own words. T-11: a multiline prompt renders one
        // row per physical line (the prompt on the first, `USER_CONT` on the rest);
        // pushing the raw text as one `Line` would weld the lines (the #186 defect).
        self.push_exchange_rule();
        let theme = self.theme.lock().unwrap().clone();
        // #738: the `irc` theme speaks in the classic client's shape — one
        // `[hh:mm] <nick> text` row per physical line. Every other theme keeps the
        // `operator@jack \u{276f} ` command shape it has always drawn.
        if theme.is_irc() {
            let clock = header_clock(
                std::env::var(CLOCK_ENV).ok().as_deref(),
                *self.clock_zone.lock().unwrap(),
            );
            let nick = self.nick.lock().unwrap().clone();
            let stamp_style = Style::default().fg(theme.resolve(Token::Timestamp));
            let nick_style = Style::default()
                .fg(theme.resolve(Token::NickUser))
                .add_modifier(Modifier::BOLD);
            let body_style = Style::default().fg(theme.resolve(Token::SpeakerUser));
            for (i, line) in text.split('\n').enumerate() {
                let lead = if i == 0 {
                    vec![
                        Span::styled(crate::irc::stamp(&clock), stamp_style),
                        Span::styled(format!("<{nick}> "), nick_style),
                    ]
                } else {
                    vec![Span::styled(crate::irc::prompt_cont(&nick), stamp_style)]
                };
                let mut spans = lead;
                spans.push(Span::styled(line.to_string(), body_style));
                self.push_styled(spans);
            }
            self.seal_assistant_block();
        } else if let Some(body) = shell_echo_body(text) {
            // #354: a `!` command reads like a terminal line under the same shell-form prompt the
            // composer showed, with the mode-switching `!` dropped and the command bold like an
            // ordinary user turn.
            let style = Style::default().fg(theme.resolve(Token::SpeakerUser));
            let (lead, lead_w) = self.shell_prompt(&theme);
            let mut lines = body.split('\n');
            if let Some(first) = lines.next() {
                let mut spans = lead;
                spans.push(Span::styled(
                    first.to_string(),
                    style.add_modifier(Modifier::BOLD),
                ));
                self.push_styled(spans);
            }
            for cont in lines {
                self.push_styled(vec![Span::styled(
                    format!("{}{cont}", " ".repeat(lead_w as usize)),
                    style,
                )]);
            }
        } else {
            let style = Style::default().fg(theme.resolve(Token::SpeakerUser));
            let mut lines = text.split('\n');
            if let Some(first) = lines.next() {
                self.push_styled(vec![Span::styled(
                    format!("{USER_PROMPT}{first}"),
                    style.add_modifier(Modifier::BOLD),
                )]);
            }
            for cont in lines {
                self.push_styled(vec![Span::styled(format!("{USER_CONT}{cont}"), style)]);
            }
        }
        self.seal_assistant_block();
    }

    /// #891: the model received queued prompt `seq` — rewrite its pending row(s) in place as the
    /// ordinary user row: same position, no `(queued)` marker, solid.
    ///
    /// The block is only touched when it still carries the text this pane wrote, because a block
    /// collapse can shift rows (`splice_block`) and rewriting a stranger's row would be worse than
    /// the duplicate this avoids. A block that cannot be verified is left alone.
    fn promote_queued_row(&self, seq: u64, text: &str) -> bool {
        let Some(entry) = self.queued_rows.lock().unwrap().get(&seq).cloned() else {
            return false;
        };
        let (row, written) = (entry.row, entry.written);
        let theme = self.theme.lock().unwrap().clone();
        let style = Style::default().fg(theme.resolve(Token::SpeakerUser));
        // The promoted block, by the same rule the pending one used.
        let mut want = Vec::new();
        let mut lines = text.split('\n');
        if let Some(first) = lines.next() {
            want.push(format!("{USER_PROMPT}{first}"));
        }
        for cont in lines {
            want.push(format!("{USER_CONT}{cont}"));
        }
        let mut t = self.transcript.lock().unwrap();
        let ours = want.len() == written.len()
            && written.iter().enumerate().all(|(i, w)| {
                t.get(row + i).is_some_and(|line| {
                    line.spans
                        .iter()
                        .map(|s| s.content.as_ref())
                        .collect::<String>()
                        == *w
                })
            });
        // A differing line count (a re-wrap, or the prompt edited in place) still promotes, but by
        // the text alone: only the rows we wrote are replaced.
        let same_len = want.len() == written.len();
        if !ours && !same_len {
            // Unverifiable: leave the pending row and let the caller's own attribution stand.
            return false;
        }
        for (i, line) in want.iter().enumerate() {
            if let Some(slot) = t.get_mut(row + i) {
                let bold = if i == 0 {
                    style.add_modifier(Modifier::BOLD)
                } else {
                    style
                };
                *slot = Line::from(Span::styled(line.clone(), bold));
            }
        }
        drop(t);
        // Keep the binding, marked delivered: a cancel after this point re-queues the prompt
        // (#332) and the next turn must promote THIS row rather than draw a second one. The table
        // is emptied at `TurnFinished`, which bounds it.
        if let Some(entry) = self.queued_rows.lock().unwrap().get_mut(&seq) {
            entry.delivered = true;
        }
        self.bump_transcript_from(row);
        true
    }

    /// #891: this row's turn was cancelled, so the row says so rather than vanishing and leaving
    /// the operator to wonder whether the prompt went.
    ///
    /// The binding is KEPT and the row goes back to undelivered: #332 puts a cancelled prompt back
    /// on the queue, so the next turn takes it and promotes this same row to solid — clearing the
    /// marker in place. Marking and re-promoting beats a fresh row beside a stale one.
    fn drop_queued_row(&self, seq: u64, marker: &str) {
        let Some(entry) = self.queued_rows.lock().unwrap().get(&seq).cloned() else {
            return;
        };
        let (row, written) = (entry.row, entry.written);
        let theme = self.theme.lock().unwrap().clone();
        let style = Style::default()
            .fg(theme.resolve(Token::SpeakerUser))
            .add_modifier(Modifier::DIM);
        let mut t = self.transcript.lock().unwrap();
        for (i, line) in written.iter().enumerate() {
            let Some(slot) = t.get_mut(row + i) else {
                continue;
            };
            // Swap the leading marker, keeping the prompt itself.
            let shown = line.strip_prefix(USER_QUEUED).map_or_else(
                || format!("{marker}{line}"),
                |rest| format!("{marker}{rest}"),
            );
            *slot = Line::from(Span::styled(shown, style));
        }
        drop(t);
        if let Some(entry) = self.queued_rows.lock().unwrap().get_mut(&seq) {
            entry.delivered = false;
        }
        self.bump_transcript_from(row);
    }

    /// #478: invalidate a cache whose first `row` lines are untouched — an in-place re-render
    /// truncated back to `row` and re-extended from there, so the heights before `row` still hold.
    fn bump_transcript_from(&self, row: usize) {
        *self.transcript_version.lock().unwrap() += 1;
        let mut valid = self.heights_valid.lock().unwrap();
        valid.1 = valid.1.min(row);
    }

    /// #478: invalidate a pure append. Every row already measured is still correct, so the cached
    /// prefix stands and the next frame wraps only the lines that were just added.
    fn bump_transcript_append(&self) {
        *self.transcript_version.lock().unwrap() += 1;
    }

    /// Mark the in-flight assistant message for an in-place re-render (#189), attributed (#145).
    ///
    /// The render re-emits the whole markdown block from where the message began, so text appears
    /// as it arrives and a table is aligned the moment its rows are complete — progressive
    /// rendering, not a message-end flush. The final (incomplete) line is **clipped** while the
    /// turn is in flight (T-18, spec §4.2/§13.4).
    ///
    /// #478: the render itself is DEFERRED to [`TuiUi::flush_stream_render`], which the next frame
    /// runs immediately before it reads the transcript. Doing it here meant every delta paid the
    /// whole message's markdown cost and a full transcript rebuild, and a delta the frame budget
    /// then held threw that work away — the budget capped the frame rate but left the cost
    /// per-event, which is the reported burn. Raising a flag instead makes the work per-FRAME, so
    /// it travels with the paint that needs it.
    fn rerender_assistant(&self) {
        self.render_dirty.store(true, Ordering::Relaxed);
    }

    /// #478: pay a deferred assistant render, if one is owed.
    ///
    /// Called at the top of [`TuiUi::draw`] (before it clones the transcript) and from
    /// [`TuiUi::seal_assistant_block`] (before it clears the buffer it would read). Cheap when
    /// nothing is owed: one relaxed load.
    fn flush_stream_render(&self) {
        if self.render_dirty.swap(false, Ordering::Relaxed) {
            self.render_assistant(true);
        }
    }

    /// Render the assistant buffer into the transcript in place; `clipped` hides the partial final
    /// line while streaming (T-18), `false` draws the whole buffer (message end / commit).
    fn render_assistant(&self, clipped: bool) {
        // #478: a render of the buffer satisfies any deferred request for one, and the counter
        // lives HERE rather than in the caller so it counts the work — revert the deferral and a
        // burst of deltas renders 64 times instead of once, which is what the guard asserts.
        self.render_dirty.store(false, Ordering::Relaxed);
        #[cfg(test)]
        self.renders.fetch_add(1, Ordering::Relaxed);
        let buf = self.assistant_buf.lock().unwrap().clone();
        if buf.is_empty() {
            return;
        }
        let message: &str = if clipped {
            clip_streaming_tail(&buf)
        } else {
            &buf
        };
        if message.is_empty() {
            return;
        }
        let start = *self.assistant_start.lock().unwrap();
        // Scope the theme/cache guards so no transcript or draw lock is taken while they are
        // held. The cache persists on `self`, so the next delta reuses these blocks (T-29).
        let theme = self.theme.lock().unwrap().clone();
        // #717: tables fit the pane, so the renderer needs the same content width the rows fold
        // at. Read before the cache guard — `answer_fold_budget` takes its own lock, and the
        // file's order puts it outside the cache.
        let available = self.answer_fold_budget();
        let lines = {
            let mut cache = self.markdown_cache.lock().unwrap();
            render_markdown_cached(message, &theme, available, &mut cache)
        };
        if lines.is_empty() {
            return;
        }
        // #319: Jack's answer is a machine output block — a `[jack]` header naming the speaker and
        // the time the message opened, then every body row behind the accent gutter. The clock is
        // read once here (the header is rebuilt on each delta, so reading it per delta would tick
        // the header while the reply streams).
        let clock = header_clock(
            std::env::var(CLOCK_ENV).ok().as_deref(),
            *self.clock_zone.lock().unwrap(),
        );
        let mut out: Vec<Line<'static>> = Vec::with_capacity(lines.len() + 1);
        // #738: the `irc` theme opens a reply with `[hh:mm] <jack>` and hangs the body under a
        // blank indent of the same width. Every other theme keeps the `[jack] <clock>` header and
        // its accent gutter, byte-for-byte.
        let irc = theme.is_irc();
        // #790: an `irc` header is not a row of its OWN — it is the PREFIX of the reply's first
        // row, exactly as the operator's own turn puts the text beside the nick (`<nick> text`),
        // so the nick can never sit alone with the reply starting on the row below it. `header` is
        // taken by the first row the loop below emits, and `cont` is what every later row hangs
        // under. The default theme still pushes its header as a standalone row, verbatim.
        let mut header: Option<Vec<Span<'static>>> = irc.then(|| {
            vec![
                Span::styled(
                    crate::irc::stamp(&clock),
                    Style::default().fg(theme.resolve(Token::Timestamp)),
                ),
                Span::styled(
                    format!("<{}> ", crate::irc::JACK_NICK),
                    Style::default()
                        .fg(theme.resolve(Token::NickJack))
                        .add_modifier(Modifier::BOLD),
                ),
            ]
        });
        // #790: the reply's continuation indent is the SAME one the operator's own continuation
        // rows already use (`prompt_cont`), so both speakers keep one left edge instead of Jack
        // getting a second, invented indent.
        let cont = crate::irc::prompt_cont(&self.nick.lock().unwrap());
        if !irc {
            out.push(Line::from(vec![
                Span::styled(
                    JACK_LABEL,
                    Style::default()
                        .fg(theme.resolve(Token::SpeakerJack))
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" {clock}"),
                    Style::default().fg(theme.resolve(Token::DimDetail)),
                ),
            ]));
        }
        let gutter = Style::default().fg(theme.resolve(Token::SpeakerJackDim));
        // #295/U8: the rows a fold splits out of ONE reply row are still that one logical line, so
        // record which rows are fold continuations in lockstep with `out`. The header row is not a
        // fold; within a reply row the first piece is the line itself and the rest are folds.
        let mut folds: Vec<FoldKind> = Vec::with_capacity(out.len() + lines.len());
        // #790: an `irc` header rides the first body row, so only the default theme still owns a
        // header fold entry of its own.
        if !irc {
            folds.push(FoldKind::Line);
        }
        // #584: the fold budget is the CONTENT width of the pane this frame will draw into, not
        // the bare constant. At an 80-column window the gutter leaves ~78 cells, so a 96-cell fold
        // row soft-wrapped inside the paragraph and was cut mid-word at column 80 anyway.
        let budget = self.answer_fold_budget();
        for line in lines {
            // A blank separator keeps the bar: the gutter runs the full height of the reply, so
            // a paragraph break is a bar with no text after it, not a hole in the mark. A row too
            // wide for the pane is folded, and every fold is prefixed with the same gutter, so a
            // wrapped reply hangs under its own lead-in instead of restarting at column 0
            // (#295/U8). The fold breaks at a word boundary where there is one (#584).
            for (row, kind) in fold_answer_spans(&line.spans, budget) {
                // #738/#790: the `irc` reply's FIRST row carries `[hh:mm] <jack> ` itself and every
                // later row (a fold, or a new paragraph line) hangs under `cont`; the default theme
                // keeps its accent gutter on every row.
                let mut spans = match header.take() {
                    Some(head) => head,
                    None if irc => vec![Span::styled(
                        cont.clone(),
                        Style::default().fg(theme.resolve(Token::Timestamp)),
                    )],
                    None => vec![Span::styled(JACK_GUTTER, gutter)],
                };
                spans.extend(row);
                out.push(Line::from(spans));
                folds.push(kind);
            }
        }
        // #790: a body that folded to nothing still owes the nick row — the header is only
        // consumed by a row that exists, so this covers the empty-body reply rather than losing
        // the speaker entirely.
        if let Some(head) = header.take() {
            out.push(Line::from(head));
            folds.push(FoldKind::Line);
        }
        // #790: the irc block may not END on an empty row — the `[hh:mm] <jack>` header already
        // separates a reply from the next one, and a trailing indent-only row is a second gap the
        // operator pays for under the composer rule. `normalise_block_text` drops the block's own
        // trailing newlines; this covers a blank row the markdown layer itself can emit (a closed
        // fence, a bare table gap). `folds` is extended in lockstep with `out` above, so the pops
        // keep the two tables the same length. INTERIOR blank rows (a paragraph break) are kept.
        if irc {
            let blank = |l: &Line<'static>| l.spans.iter().all(|s| s.content.trim().is_empty());
            while out.len() > 1 && out.last().is_some_and(blank) {
                // `FoldKind` is `Copy`, so `drop(..)` on its `Option` would be a no-op.
                let _ = out.pop();
                let _ = folds.pop();
            }
        }
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        // #478: the row the rewrite actually starts from — `start` when the block still exists,
        // else the live tail (the truncate below is skipped, so the append happens there).
        let from = start.min(t.len());
        if start <= t.len() {
            t.truncate(start);
            fr.truncate(start);
        }
        // Both tables are written to the same length in one place, so they cannot drift (#295/U8).
        fr.resize(t.len(), FoldKind::Line);
        t.extend(out);
        fr.extend(folds);
        drop(fr);
        drop(t);
        self.bump_transcript_from(from);
    }

    /// Seal the current assistant message block (#189). Any line that is **not** part of the
    /// message — a tool call/result, a notice, an error, the user's own turn — ends the block, so
    /// the next assistant delta opens a NEW block instead of re-rendering over those lines. Without
    /// this, [`TuiUi::rerender_assistant`]'s "truncate back to the message start" reclaims
    /// interleaved output and erases it — the tool-call line between two text messages, the defect
    /// gate12/gate15 catch and the `post_tool_answer_*` unit test caught.
    fn seal_assistant_block(&self) {
        // #478: a deferred render still owed for this block must land before the buffer it reads
        // is cleared, or the streamed text would be sealed away unrendered.
        self.flush_stream_render();
        self.assistant_buf.lock().unwrap().clear();
        // Never two of these held at once: `seal_thinking_block` takes transcript → assistant_start,
        // so holding assistant_start across the transcript lock here would invert that order.
        let start = *self.assistant_start.lock().unwrap();
        let end = self.transcript.lock().unwrap().len();
        *self.assistant_start.lock().unwrap() = end;
        // #515 gap 1: the rows just sealed are the answer's DRAFT until something else ends this
        // block, and a draft is what the language guard can still reject. Remembering the range
        // here — and only here — is what lets the rejection take those exact rows back; by the
        // time the guard classifies the reply, `assistant_start` has already moved PAST them, so
        // the anchor alone could never find them.
        *self.draft_span.lock().unwrap() = (start < end).then_some((start, end));
    }

    /// #790: whether the block-end spacer row is owed at all — one theme decision, in one place,
    /// so the gap after a reply cannot drift per call site. The irc theme already separates a
    /// reply with its `[hh:mm] <jack>` header and paints its paragraphs as indent-only rows, so a
    /// spacer there is a second empty row; every other theme keeps exactly one.
    fn seal_assistant_spacer(&self) -> bool {
        !self.theme.lock().unwrap().is_irc()
    }

    /// #515 gap 1: take a rejected draft's rows back off the screen and leave ONE marker row.
    ///
    /// The draft is already painted twice over when the guard rejects it: it streamed out in
    /// `AssistantTextDelta`s, and `AssistantTextDone` sealed it, so it is committed rows of the
    /// transcript. `assistant_start` sits *after* them, which is why the anchor cannot be used to
    /// remove them — [`TuiUi::seal_assistant_block`] remembered the range instead (`draft_span`).
    /// Both the committed rows and any still-streaming buffer go, so the operator is never left
    /// reading an answer the harness threw away (issue #515 note 32922).
    fn seal_discarded_draft(&self, cause: &str) {
        // The live buffer first: a draft still in flight has no committed span yet, and clearing
        // it here also makes `seal_assistant_block`'s owed flush a no-op instead of a re-paint of
        // the very text being discarded.
        self.assistant_buf.lock().unwrap().clear();
        let span = self.draft_span.lock().unwrap().take();
        let mut from = None;
        {
            let mut t = self.transcript.lock().unwrap();
            let mut fr = self.fold_rows.lock().unwrap();
            if let Some((start, end)) = span {
                // Only a range still inside the transcript is this draft; a rewind or a splice may
                // have moved the tail out from under the anchor since it was recorded.
                let end = end.min(t.len());
                if start <= end {
                    drop(t.splice(start..end, Vec::new()));
                    drop(fr.splice(start..end, Vec::new()));
                    from = Some(start);
                }
            }
        }
        if let Some(start) = from {
            self.bump_transcript_from(start);
        }
        self.push_line(format!("[discarded] {cause} — redoing the answer"));
        self.seal_assistant_block();
    }

    /// Render the **live** thinking block in place (**T-24**): truncate back to
    /// [`TuiUi::thinking_start`] and re-emit the whole dimmed block, so reasoning streams visibly
    /// and a collapse toggle mid-stream rewrites the same rows instead of appending a second copy.
    /// `clipped` hides the partial final line while the stream is in flight (the T-18 rule).
    fn render_thinking(&self, clipped: bool) {
        let buf = self.thinking_buf.lock().unwrap().clone();
        if buf.is_empty() {
            return;
        }
        let text: &str = if clipped {
            clip_streaming_tail(&buf)
        } else {
            &buf
        };
        if text.is_empty() {
            return;
        }
        let collapsed = *self.thinking_collapsed.lock().unwrap();
        let elapsed = self
            .thinking_started
            .lock()
            .unwrap()
            .map(|started| started.elapsed());
        let lines = thinking_lines(text, collapsed, &self.theme.lock().unwrap(), elapsed);
        let start = *self.thinking_start.lock().unwrap();
        let n = lines.len();
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        // #478: same rule as `render_assistant` — the prefix that survives is whatever the rewrite
        // did not touch.
        let from = start.min(t.len());
        if start <= t.len() {
            t.truncate(start);
            fr.truncate(start);
        }
        // Both tables are written to the same length in one place, so they cannot drift (#295/U8).
        fr.resize(t.len(), FoldKind::Line);
        t.extend(lines);
        // Reasoning rows are never a reply fold, so every one of them is its own logical line.
        fr.extend(vec![FoldKind::Line; n]);
        drop(fr);
        drop(t);
        *self.thinking_len.lock().unwrap() = n;
        self.bump_transcript_from(from);
    }

    /// Commit the live thinking block, if one is open (**T-24**), recording its transcript range so
    /// the collapse toggle can rewrite it later — then point the assistant block at the tail so the
    /// answer (which follows reasoning) starts below it.
    fn seal_thinking_block(&self) {
        let text = std::mem::take(&mut *self.thinking_buf.lock().unwrap());
        if text.is_empty() {
            // Nothing open: leave the assistant bookkeeping untouched — a streaming assistant
            // message re-renders in place, and resetting its start here would duplicate every line.
            return;
        }
        let start = *self.thinking_start.lock().unwrap();
        let len = *self.thinking_len.lock().unwrap();
        let elapsed = self
            .thinking_started
            .lock()
            .unwrap()
            .take()
            .map(|started| started.elapsed());
        let collapsed = *self.thinking_collapsed.lock().unwrap();
        self.thinking_blocks.lock().unwrap().push(ThinkingBlock {
            start,
            len,
            text,
            elapsed,
            collapsed,
        });
        // Read the length first: `assistant_start` then `transcript` in one expression would nest
        // the two locks in the opposite order to `rerender_committed_thinking` (transcript →
        // assistant_start), and the key reader and the turn loop run on different threads.
        let end = self.transcript.lock().unwrap().len();
        *self.assistant_start.lock().unwrap() = end;
    }

    /// Collapse/expand the rendered thinking blocks (**T-24**) — the effect behind `Ctrl-R`.
    ///
    /// Rewrites the live block (if reasoning is still streaming) and every committed block in place;
    /// the transcript's flat rows are spliced, so no thinking block is ever drawn twice.
    pub fn toggle_thinking(&self) {
        let now_collapsed = {
            let mut collapsed = self.thinking_collapsed.lock().unwrap();
            *collapsed = !*collapsed;
            *collapsed
        };
        // #358: `ctrl+r` is the GLOBAL reasoning switch, the same way `ctrl+o` is for tools — it
        // sets every committed block to the new preference, overriding any per-block click.
        for block in self.thinking_blocks.lock().unwrap().iter_mut() {
            block.collapsed = now_collapsed;
        }
        // A block that is still streaming keeps its partial-tail clip (the T-18 rule): the summary
        // counts the rows the block actually holds, so an unclipped rewrite would claim a line that
        // is not drawn yet. A sealed block has an empty `thinking_buf`; its rows are re-rendered from
        // the recorded range by `rerender_committed_thinking` below.
        let live = !self.thinking_buf.lock().unwrap().is_empty();
        self.render_thinking(live);
        self.rerender_committed_thinking();
        self.draw();
    }

    /// Whether thinking is currently drawn collapsed (**T-24**).
    #[must_use]
    pub fn thinking_collapsed(&self) -> bool {
        *self.thinking_collapsed.lock().unwrap()
    }

    /// Every collapsible block as `(first transcript row, ref)`, in reading order (#358).
    fn block_anchors(&self) -> Vec<(usize, BlockRef)> {
        let mut out: Vec<(usize, BlockRef)> = self
            .thinking_blocks
            .lock()
            .unwrap()
            .iter()
            .enumerate()
            .map(|(i, block)| (block.start, BlockRef::Think(i)))
            .collect();
        out.extend(
            self.tool_runs
                .lock()
                .unwrap()
                .iter()
                .enumerate()
                .map(|(i, run)| (run.start, BlockRef::Run(i))),
        );
        out.sort_by_key(|(start, _)| *start);
        out
    }

    /// The collapsible block whose rows contain transcript line `row` (#358) — what a click on the
    /// pane resolves through
    fn block_at(&self, row: usize) -> Option<BlockRef> {
        let thoughts = self.thinking_blocks.lock().unwrap();
        if let Some((i, _)) = thoughts
            .iter()
            .enumerate()
            .find(|(_, block)| row >= block.start && row < block.start + block.len)
        {
            return Some(BlockRef::Think(i));
        }
        drop(thoughts);
        let runs = self.tool_runs.lock().unwrap();
        runs.iter()
            .enumerate()
            .find(|(_, run)| row >= run.start && row < run.start + run.len)
            .map(|(i, _)| BlockRef::Run(i))
    }

    /// A block's first transcript row (#358) — where the focus marker is drawn.
    fn block_start(&self, which: BlockRef) -> Option<usize> {
        match which {
            BlockRef::Run(i) => self.tool_runs.lock().unwrap().get(i).map(|run| run.start),
            BlockRef::Think(i) => self
                .thinking_blocks
                .lock()
                .unwrap()
                .get(i)
                .map(|block| block.start),
        }
    }

    /// Expand or collapse ONE block (#358) — the effect behind a click on its row, or `Enter` on a
    /// focused block. Returns `false` when `which` does not exist.
    pub fn toggle_block(&self, which: BlockRef) -> bool {
        match which {
            BlockRef::Run(i) => self.toggle_run(i),
            BlockRef::Think(i) => self.toggle_think(i),
        }
    }

    /// Splice one block's rows in place and move every anchor below it (#358). The caller holds no
    /// locks. A selection is dropped: its endpoints are transcript line indices, and the rows below
    /// the splice move, so keeping it would silently re-point at different text.
    fn splice_block(&self, start: usize, old_len: usize, rows: &[Line<'static>]) {
        // Lock order matches `rerender_committed_thinking`: blocks, then the transcript, then the
        // anchors. Never the reverse.
        let mut thoughts = self.thinking_blocks.lock().unwrap();
        let mut runs = self.tool_runs.lock().unwrap();
        let mut thinking_start = self.thinking_start.lock().unwrap();
        let mut t = self.transcript.lock().unwrap();
        // #295/U8: the fold table is spliced in lockstep with the transcript, always after it.
        let mut fr = self.fold_rows.lock().unwrap();
        let mut assistant_start = self.assistant_start.lock().unwrap();
        let end = (start + old_len).min(t.len());
        if start > end {
            return;
        }
        drop(t.splice(start..end, rows.iter().cloned()));
        // Spliced-in rows are tool cards / notices / reasoning, never a reply fold (#295/U8).
        drop(fr.splice(start..end, vec![FoldKind::Line; rows.len()]));
        let delta = rows.len() as isize - (end - start) as isize;
        if delta != 0 {
            for block in thoughts.iter_mut() {
                if block.start >= end {
                    block.start = (block.start as isize + delta) as usize;
                }
            }
            for run in runs.iter_mut() {
                if run.start >= end {
                    run.start = (run.start as isize + delta) as usize;
                }
            }
            if *assistant_start >= end {
                *assistant_start = (*assistant_start as isize + delta).max(0) as usize;
            }
            if *thinking_start >= end {
                *thinking_start = (*thinking_start as isize + delta).max(0) as usize;
            }
            // #685: a notice's detail is keyed by its transcript row, so it must move with the
            // rows the same way the block anchors above do — otherwise expanding a tool card
            // would make the full-detail view restore a notice's text onto a stranger's line.
            {
                let mut notes = self.notice_blocks.lock().unwrap();
                for note in notes.iter_mut() {
                    if note.start >= end {
                        note.start = (note.start as isize + delta).max(0) as usize;
                    }
                }
            }
        }
        drop(assistant_start);
        drop(t);
        drop(thinking_start);
        drop(runs);
        drop(thoughts);
        *self.selection.lock().unwrap() = None;
        self.bump_transcript();
    }

    /// Toggle one tool run between its collapsed and inline-expanded form (#358).
    fn toggle_run(&self, i: usize) -> bool {
        let (start, old_len, expanded, rows) = {
            let runs = self.tool_runs.lock().unwrap();
            let Some(run) = runs.get(i) else {
                return false;
            };
            let rows = if run.expanded {
                run.collapsed.clone()
            } else {
                run.inline.clone()
            };
            (run.start, run.len, run.expanded, rows)
        };
        self.splice_block(start, old_len, &rows);
        if let Some(run) = self.tool_runs.lock().unwrap().get_mut(i) {
            run.len = rows.len();
            run.expanded = !expanded;
        }
        self.bump_transcript();
        self.draw();
        true
    }

    /// Toggle one reasoning block between its dim summary row and its full text (#358).
    fn toggle_think(&self, i: usize) -> bool {
        let theme = self.theme.lock().unwrap().clone();
        let (start, old_len, collapsed, rows) = {
            let blocks = self.thinking_blocks.lock().unwrap();
            let Some(block) = blocks.get(i) else {
                return false;
            };
            let rows = thinking_lines(&block.text, !block.collapsed, &theme, block.elapsed);
            (block.start, block.len, block.collapsed, rows)
        };
        self.splice_block(start, old_len, &rows);
        if let Some(block) = self.thinking_blocks.lock().unwrap().get_mut(i) {
            block.len = rows.len();
            block.collapsed = !collapsed;
        }
        self.bump_transcript();
        self.draw();
        true
    }

    /// The focused block, if any (#358).
    #[must_use]
    pub fn focused_block(&self) -> Option<BlockRef> {
        *self.focus.lock().unwrap()
    }

    /// Handle `Tab` / `shift+Tab` / `Enter` against the collapsible blocks (#358). Returns whether
    /// the key was consumed; the caller decides when the composer is empty and the dropdown closed.
    pub fn block_key(&self, key: BlockKey) -> bool {
        let anchors = self.block_anchors();
        match key {
            BlockKey::Clear => {
                let had = self.focus.lock().unwrap().take().is_some();
                if had {
                    self.draw();
                }
                had
            }
            BlockKey::FocusNext | BlockKey::FocusPrev => {
                if anchors.is_empty() {
                    return false;
                }
                let current = *self.focus.lock().unwrap();
                let at = current.and_then(|c| anchors.iter().position(|(_, b)| *b == c));
                let next = match (at, key) {
                    // `shift+tab` only WALKS an open focus; it never opens one. That is what keeps
                    // `shift+tab mode` (T-40) working until the operator `tab`s into focus mode.
                    (None, BlockKey::FocusPrev) => return false,
                    (None, _) => 0,
                    (Some(i), BlockKey::FocusNext) => (i + 1) % anchors.len(),
                    (Some(i), _) => (i + anchors.len() - 1) % anchors.len(),
                };
                *self.focus.lock().unwrap() = Some(anchors[next].1);
                self.draw();
                true
            }
            BlockKey::Toggle => {
                let Some(focused) = *self.focus.lock().unwrap() else {
                    return false;
                };
                self.toggle_block(focused)
            }
        }
    }

    /// Re-render every committed thinking block at the current collapse setting (**T-24**).
    ///
    /// Walks the blocks **last first**, so a splice only ever shifts rows of blocks that have
    /// already been rewritten; after each splice the later blocks' `start` (and the assistant
    /// block's anchor, when it sits below) move by the same delta.
    fn rerender_committed_thinking(&self) {
        let theme = self.theme.lock().unwrap().clone();
        let mut blocks = self.thinking_blocks.lock().unwrap();
        if blocks.is_empty() {
            return;
        }
        // Finished tool runs sit below the reasoning they followed; a thinking splice changes the
        // row count above them, so their recorded anchors move by the same delta (#336). Taken
        // BEFORE the transcript, the order [`TuiUi::toggle_block`] uses — two threads holding these
        // in opposite orders is a deadlock, not a slowdown.
        let mut tool_runs = self.tool_runs.lock().unwrap();
        let mut t = self.transcript.lock().unwrap();
        let mut fr = self.fold_rows.lock().unwrap();
        let mut assistant_start = self.assistant_start.lock().unwrap();
        for i in (0..blocks.len()).rev() {
            let new_lines = thinking_lines(
                &blocks[i].text,
                blocks[i].collapsed,
                &theme,
                blocks[i].elapsed,
            );
            let start = blocks[i].start;
            let old_len = blocks[i].len;
            let end = (start + old_len).min(t.len());
            if start > end {
                continue;
            }
            // The `Splice` applies on drop; drop it before touching `t` again.
            drop(t.splice(start..end, new_lines.iter().cloned()));
            let new_len = new_lines.len();
            // Reasoning rows are never a reply fold (#295/U8).
            drop(fr.splice(start..end, vec![FoldKind::Line; new_len]));
            blocks[i].len = new_len;
            let delta = new_len as isize - old_len as isize;
            if delta != 0 {
                for later in blocks.iter_mut().skip(i + 1) {
                    later.start = (later.start as isize + delta) as usize;
                }
                if *assistant_start > start {
                    *assistant_start = (*assistant_start as isize + delta) as usize;
                }
                for run in tool_runs.iter_mut() {
                    if run.start >= end {
                        run.start = (run.start as isize + delta) as usize;
                    }
                }
            }
        }
        drop(assistant_start);
        drop(t);
        drop(tool_runs);
        drop(blocks);
        self.bump_transcript();
    }

    /// Open the running card for a tool call (#319). The transcript gets nothing yet: tool output
    /// is its own layer, and it collapses to one badge line when the call finishes.
    fn card_start(&self, call_id: &str, name: &str, input: &serde_json::Value) {
        // A sub-agent is drawn as a row in the pinned tree, not as a tool card: it is long-lived
        // and its own run has its own activity.
        if name == "Agent" {
            // #370: an agent row has exactly ONE producer — the child's own `AgentStarted`, which
            // carries the spawn id every later child event is keyed by. The lead's dispatch used to
            // push a *provisional* row here too, under the model's tool-use id, so one child could
            // draw twice: a background dispatch returns before the child announces itself, and
            // whichever order those two events arrived in left a closed `✔ 0s · 0 tools` dispatch
            // row beside the child's live row. Nothing is lost by not drawing it — a child that
            // exists always announces itself, and a dispatch that never spawns never becomes a row.
            return;
        }
        let card = ToolCard {
            call_id: call_id.to_string(),
            summary: tool_render::card_summary(name, input),
            started: Instant::now(),
            full: String::new(),
        };
        let mut cards = self.tool_cards.lock().unwrap();
        if let Some(existing) = cards.iter_mut().find(|c| c.call_id == call_id) {
            existing.summary = card.summary;
            existing.started = card.started;
        } else {
            cards.push(card);
        }
    }

    /// Append a chunk to a running card's output (#319). The tail is the last [`CARD_TAIL`] lines
    /// of everything received, so it scrolls in place; the whole text is kept for the pager.
    fn card_delta(&self, call_id: &str, chunk: &str) {
        let mut cards = self.tool_cards.lock().unwrap();
        if let Some(card) = cards.iter_mut().find(|c| c.call_id == call_id) {
            card.full.push_str(chunk);
        }
    }

    /// Collapse a finished card into its run (#319, #336, #358) and keep the full output for the
    /// expand pager and the full-screen transcript view. Only a failure is red; success is green
    /// and a denial is a warning.
    ///
    /// The transcript receives the run's **collapsed** rows: one summary row — the call's own
    /// header when it stands alone, an aggregate (`▸ 6 reads · 2 searches · 1 edit  ✔ 12.4s`) when
    /// it follows another call with no prose between — plus the first error lines of a failure
    /// (#336 — the reason stays visible without expanding). The expanded rows are recorded in
    /// [`ToolRun`] and spliced in on a click, `tab`+`enter`, or the `ctrl+o` view, so collapse
    /// never truncates what is persisted.
    fn card_finish(&self, call_id: &str, outcome: &crate::ToolOutcome) {
        let card = {
            let mut cards = self.tool_cards.lock().unwrap();
            cards
                .iter()
                .position(|c| c.call_id == call_id)
                .map(|i| cards.remove(i))
        };
        // A sub-agent row completes in the tree instead of leaving a transcript badge — and this
        // event is the *Agent call* returning, not the child finishing (#370): for a background
        // dispatch it returns at once, while the child is still running. The child's own
        // `AgentFinished` owns the row's outcome, so there is nothing to close here.
        let Some(card) = card else { return };
        let elapsed = card.started.elapsed();
        let theme = self.theme.lock().unwrap().clone();
        let style = |tone: Tone| match tone {
            Tone::Plain => Style::default().fg(theme.resolve(Token::StatusText)),
            Tone::Dim => Style::default().fg(theme.resolve(Token::DimDetail)),
            Tone::Success => Style::default().fg(theme.resolve(Token::Success)),
            Tone::Warning => Style::default().fg(theme.resolve(Token::Warning)),
            Tone::Error => Style::default().fg(theme.resolve(Token::Error)),
            Tone::Accent => Style::default().fg(theme.resolve(Token::SpeakerJack)),
        };
        // The body is the kind's own view (an Edit diff, a Read without its gutter). A failure
        // prefers the live output the sink captured, because `ToolOutcome::Error` for `Bash`
        // carries only `Exit code N` while the stderr arrived as live chunks.
        let tool = self.tool_names.lock().unwrap().get(call_id).cloned();
        let body: Vec<String> = match outcome {
            crate::ToolOutcome::Error { message } => {
                let live: Vec<String> = card.full.lines().map(str::to_string).collect();
                if live.is_empty() {
                    message.lines().map(str::to_string).collect()
                } else {
                    live
                }
            }
            _ => tool_render::card_body(tool.as_deref(), outcome),
        };
        let total_lines = tool_render::card_line_count(outcome);
        // #358: the visible one-liner names what the call RETURNED as well as how much of it
        // there was. Only a `ToolOutcome::Ok` can carry a phrase, and only a typed one: a failure's
        // result is the `✘ exit N` the header already shows, and raw output must never reach the
        // header — the collapsed card's contract is that the body is not drawn in the chat pane.
        let result = match outcome {
            crate::ToolOutcome::Ok { .. } => {
                tool_render::card_result_summary(tool.as_deref(), outcome)
            }
            crate::ToolOutcome::Error { .. } | crate::ToolOutcome::Denied { .. } => None,
        };
        let (header_text, tone) = tool_render::card_header(
            &card.summary,
            outcome,
            elapsed,
            total_lines,
            result.as_deref(),
        );
        // #738: the `irc` theme draws one classic-client line per call —
        // `[hh:mm] -:- jack runs: git status   [ok 0.4s]` — with the verdict as a bracketed tag.
        // Every other theme keeps the #319/#358 header row byte-for-byte.
        let header = if theme.is_irc() {
            let clock = header_clock(
                std::env::var(CLOCK_ENV).ok().as_deref(),
                *self.clock_zone.lock().unwrap(),
            );
            let verb = crate::irc::tool_verb(tool.as_deref());
            let arg = crate::irc::tool_arg(&card.summary);
            let verdict = match outcome {
                crate::ToolOutcome::Ok { .. } => Some(format!(
                    "ok {}",
                    crate::status::fmt_span(elapsed.as_secs_f64(), 1)
                )),
                crate::ToolOutcome::Error { message } => {
                    let exit = message
                        .lines()
                        .next()
                        .and_then(|line| line.strip_prefix("Exit code "))
                        .and_then(|rest| rest.trim().parse::<i32>().ok());
                    Some(match exit {
                        Some(code) => format!("err exit {code}"),
                        None => "err".to_string(),
                    })
                }
                crate::ToolOutcome::Denied { .. } => Some("denied".to_string()),
            };
            let tag = verdict
                .as_deref()
                .map(|v| format!("   [{v}]"))
                .unwrap_or_default();
            Line::from(vec![
                Span::styled(
                    crate::irc::stamp(&clock),
                    Style::default().fg(theme.resolve(Token::Timestamp)),
                ),
                Span::styled(
                    format!("-:- {} {verb}: ", crate::irc::JACK_NICK),
                    Style::default().fg(theme.resolve(Token::RoleLabel)),
                ),
                Span::styled(arg, Style::default().fg(theme.resolve(Token::ToolLine))),
                Span::styled(tag, style(tone)),
            ])
        } else {
            Line::from(Span::styled(header_text, style(tone)))
        };
        // A failure keeps its first error lines visible while collapsed (#336).
        let (error_preview, error_hidden) = match outcome {
            crate::ToolOutcome::Error { message } => (
                tool_render::card_error_preview(message, &card.full, 2),
                tool_render::card_error_hidden(message, &card.full, 2),
            ),
            _ => (Vec::new(), 0),
        };
        // #358: the per-row `… +N lines (key to expand)` hint is retired — the expand key is
        // advertised ONCE in the footer ([`Keymap::composer_hints`]), so a column of collapsed
        // blocks no longer repeats it. The hidden count still rides the header's `· N lines` tail
        // (the #319 contract the `tui-parity` U6 arm measures).
        //
        // #360: for a FAILURE that tail is the wrong number — it counts the outcome message
        // (`Exit code 7` = 1), not the live stderr the block actually truncates — so the remainder
        // is named here instead, in the collapsed shape where the truncation happens.
        //
        // `error_preview.is_empty()` is the guard that keeps a success unchanged: only a failure
        // fills it, so a success keeps its own `· N lines` tail and gains no remainder row (the
        // #319 shape the `tui-parity` U6 arm measures).
        let remainder = if error_preview.is_empty() {
            None
        } else {
            (error_hidden > 0).then(|| {
                Line::from(Span::styled(
                    format!(
                        "{}{}",
                        tool_render::TOOL_RESULT,
                        tool_render::card_remainder(error_hidden)
                    ),
                    style(Tone::Dim),
                ))
            })
        };
        let mut preview_rows: Vec<Line<'static>> = Vec::new();
        for line in &error_preview {
            preview_rows.push(Line::from(Span::styled(
                format!("{}{line}", tool_render::TOOL_RESULT),
                style(Tone::Error),
            )));
        }
        let mut body_rows: Vec<Line<'static>> = Vec::new();
        for line in &body {
            body_rows.push(Line::from(Span::styled(
                format!("{}{line}", tool_render::TOOL_RESULT),
                style(Tone::Plain),
            )));
        }
        let member = ToolMember {
            header,
            body: body_rows,
            error_preview: preview_rows,
            remainder,
            name: tool.clone().unwrap_or_default(),
            failed: matches!(outcome, crate::ToolOutcome::Error { .. }),
            elapsed,
            pre: Vec::new(),
        };
        // The pager carries the same body, so `ctrl+g` shows the identical output.
        let pager = CardPager {
            title: card.summary.clone(),
            lines: body,
        };
        self.finished_cards
            .lock()
            .unwrap()
            .insert(call_id.to_string(), pager);
        *self.last_finished_card.lock().unwrap() = Some(call_id.to_string());
        self.commit_member(member, true);
    }

    /// Commit a tool call's member into the committed transcript as a run (#358).
    ///
    /// Split out of [`Self::card_finish`] so the interrupted-call flush (#293) commits through the
    /// exact same path: an in-flight call that a cancelled turn abandons must land in the
    /// transcript the same way a finished one does — same run merging, same anchor fixups — or the
    /// two would drift into different byte shapes for the same column.
    ///
    /// `merge_adjacent` is false only for the interrupted flush. A merged run draws the aggregate
    /// summary (`▸ 2 calls`) instead of the members' own headers, which would silently drop the
    /// `◌ interrupted` marker and present the abandoned call as part of a finished run.
    fn commit_member(&self, mut member: ToolMember, merge_adjacent: bool) {
        let theme = self.theme.lock().unwrap().clone();
        // #358: consecutive calls between two pieces of prose become ONE run with one summary row.
        // A run starts where the previous one ended and nothing has been drawn since — any prose,
        // notice or error ends adjacency, which is exactly what "between two pieces of Jack prose"
        // means. Committed reasoning does NOT end it: a thought between two calls is absorbed into
        // the run, because done-when (a) asks for one summary row for a turn of calls *and*
        // reasoning. The splice is at the tail, so no later anchor moves.
        // Lock order matches `splice_block`: reasoning, then runs, then the transcript, then anchors.
        let mut thoughts = self.thinking_blocks.lock().unwrap();
        let mut runs = self.tool_runs.lock().unwrap();
        let mut thinking_start = self.thinking_start.lock().unwrap();
        let mut t = self.transcript.lock().unwrap();
        // #295/U8: spliced in lockstep with the transcript, after it.
        let mut fr = self.fold_rows.lock().unwrap();
        let mut assistant_start = self.assistant_start.lock().unwrap();
        let tail = t.len();
        let merge = runs
            .iter()
            .enumerate()
            .next_back()
            .filter(|_| merge_adjacent)
            .and_then(|(i, run)| {
                let end = run.start + run.len;
                (end <= tail).then_some((i, end))
            });
        // The rows a merge would swallow: exactly the committed thinking blocks that cover
        // `end..tail`. A row no block covers — prose, a notice, an error preview — ends adjacency.
        let covered = merge.and_then(|(i, end)| {
            thinking_covering(&thoughts, end..tail).map(|indices| (i, indices))
        });
        if let Some((i, indices)) = covered {
            // Remove last-first so the earlier indices stay valid, then restore arrival order.
            let mut absorbed: Vec<ThinkingBlock> =
                indices.iter().rev().map(|k| thoughts.remove(*k)).collect();
            absorbed.reverse();
            member.pre = absorbed;
            let run = &mut runs[i];
            run.members.push(member);
            run.collapsed = run_collapsed(&run.members, &theme);
            run.inline = run_inline(&run.members, &theme);
            run.full = run_full(&run.members, &theme);
            let next = if run.expanded {
                run.inline.clone()
            } else {
                run.collapsed.clone()
            };
            let start = run.start;
            drop(t.splice(start..tail, next.iter().cloned()));
            // A merged run's rows are tool cards, never a reply fold (#295/U8).
            drop(fr.splice(start..tail, vec![FoldKind::Line; next.len()]));
            run.len = next.len();
            // The span `start..tail` held the run PLUS any absorbed thinking rows; only anchors
            // below it move.
            let delta = next.len() as isize - (tail - start) as isize;
            if delta != 0 {
                for block in thoughts.iter_mut() {
                    if block.start >= tail {
                        block.start = (block.start as isize + delta).max(0) as usize;
                    }
                }
                if *assistant_start >= tail {
                    *assistant_start = (*assistant_start as isize + delta).max(0) as usize;
                }
                if *thinking_start >= tail {
                    *thinking_start = (*thinking_start as isize + delta).max(0) as usize;
                }
            }
        } else {
            // A thought that arrived BEFORE the first call of a turn belongs to the same reasoning
            // run (#358): folding only the between-call ones leaves a stray `▸ thought` pill above
            // the summary — the column the operator complained about. Absorb the contiguous blocks
            // that end exactly at this call and start the run where the earliest one began.
            let mut leading = Vec::new();
            let mut cursor = tail;
            for k in (0..thoughts.len()).rev() {
                let end = thoughts[k].start + thoughts[k].len;
                if end > cursor {
                    continue;
                }
                if end < cursor {
                    break;
                }
                leading.push(k);
                cursor = thoughts[k].start;
            }
            leading.reverse();
            if !leading.is_empty() {
                member.pre = leading.iter().rev().map(|k| thoughts.remove(*k)).collect();
                member.pre.reverse();
            }
            let members = vec![member];
            let collapsed = run_collapsed(&members, &theme);
            let start = cursor;
            let len = collapsed.len();
            drop(t.splice(start..tail, collapsed.iter().cloned()));
            // Tool-run rows are never a reply fold (#295/U8).
            drop(fr.splice(start..tail, vec![FoldKind::Line; len]));
            let delta = len as isize - (tail - start) as isize;
            if delta != 0 {
                for block in thoughts.iter_mut() {
                    if block.start >= tail {
                        block.start = (block.start as isize + delta).max(0) as usize;
                    }
                }
                if *assistant_start >= tail {
                    *assistant_start = (*assistant_start as isize + delta).max(0) as usize;
                }
                if *thinking_start >= tail {
                    *thinking_start = (*thinking_start as isize + delta).max(0) as usize;
                }
            }
            runs.push(ToolRun {
                start,
                len,
                collapsed,
                inline: run_inline(&members, &theme),
                full: run_full(&members, &theme),
                expanded: false,
                members,
            });
        }
        drop(assistant_start);
        drop(t);
        drop(thinking_start);
        drop(runs);
        drop(thoughts);
        self.bump_transcript();
    }

    /// Commit any tool call still in flight as an interrupted row (#293, T-07).
    ///
    /// A call opens a card at `ToolCallRequested` and only `ToolCallFinished` collapses it into
    /// the transcript. A turn that is cancelled or errors mid-call never delivers that finish, so
    /// the header the operator watched never commits and the call vanishes from the record — the
    /// one row that says *what Jack was doing when it stopped*. This flushes each survivor in
    /// place, through the same [`Self::commit_member`] path a finished call uses, with `◌
    /// interrupted` where `✔ ok 1.2s · N lines` would be: Jack's own voice, and honestly silent
    /// about how the call would have ended.
    ///
    /// Only the live pane's cards are touched — a finished call already removed its own card, so a
    /// normal turn end flushes nothing and every existing shape is byte-identical.
    fn flush_interrupted_calls(&self) {
        let cards: Vec<ToolCard> = {
            let mut cards = self.tool_cards.lock().unwrap();
            std::mem::take(&mut *cards)
        };
        if cards.is_empty() {
            return;
        }
        let theme = self.theme.lock().unwrap().clone();
        let style = |tone: Tone| match tone {
            Tone::Plain => Style::default().fg(theme.resolve(Token::StatusText)),
            Tone::Dim => Style::default().fg(theme.resolve(Token::DimDetail)),
            Tone::Success => Style::default().fg(theme.resolve(Token::Success)),
            Tone::Warning => Style::default().fg(theme.resolve(Token::Warning)),
            Tone::Error => Style::default().fg(theme.resolve(Token::Error)),
            Tone::Accent => Style::default().fg(theme.resolve(Token::SpeakerJack)),
        };
        for card in cards {
            let tool = self.tool_names.lock().unwrap().get(&card.call_id).cloned();
            // The live output is all that is known: an interrupted call has no outcome row to
            // describe, so the captured tail is the body and none of it is claimed as a success.
            let body: Vec<String> = card.full.lines().map(str::to_string).collect();
            let body_rows: Vec<Line<'static>> = body
                .iter()
                .map(|line| {
                    Line::from(Span::styled(
                        format!("{}{line}", tool_render::TOOL_RESULT),
                        style(Tone::Plain),
                    ))
                })
                .collect();
            let header = Line::from(Span::styled(
                format!("{}  \u{25cc} interrupted", card.summary),
                style(Tone::Warning),
            ));
            self.commit_member(
                ToolMember {
                    header,
                    body: body_rows,
                    error_preview: Vec::new(),
                    remainder: None,
                    name: tool.unwrap_or_default(),
                    failed: false,
                    elapsed: card.started.elapsed(),
                    pre: Vec::new(),
                },
                false,
            );
        }
    }

    /// Replace the live task list from a `TodoWrite` call's arguments (#295 gap 4).
    ///
    /// Only the `todos` array is read; an item without a `content` string is skipped rather than
    /// rendered as an empty row. An absent/!=array `todos` leaves the previous list alone — a
    /// malformed call must not erase a list the operator is looking at.
    fn capture_tasks(&self, input: &serde_json::Value) {
        let Some(items) = input.get("todos").and_then(serde_json::Value::as_array) else {
            return;
        };
        let tasks: Vec<TaskItem> = items
            .iter()
            .filter_map(|item| {
                let content = item.get("content").and_then(serde_json::Value::as_str)?;
                let status = item
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("pending");
                Some(TaskItem {
                    content: content.to_string(),
                    status: status.to_string(),
                })
            })
            .collect();
        *self.tasks.lock().unwrap() = tasks;
    }

    /// Open or close the task list (#295 gap 4).
    ///
    /// A no-op when the model has never written a checklist: `ctrl+t` on a session with no tasks
    /// would open an empty panel, which is the dead-key class this tree bans. The idle hint names
    /// the key only when there is a list to open, so the operator is never told about a key that
    /// does nothing.
    pub fn toggle_task_list(&self) {
        if self.tasks.lock().unwrap().is_empty() {
            return;
        }
        {
            let mut open = self.task_list_open.lock().unwrap();
            *open = !*open;
        }
        self.draw();
    }

    /// Whether the task-list panel is open (#295 gap 4) — the key reader routes `Esc` through it.
    #[must_use]
    pub fn task_list_open(&self) -> bool {
        *self.task_list_open.lock().unwrap()
    }

    /// How many tasks the model's live list holds (#295 gap 4). `0` means "no list", which is what
    /// suppresses both the key hint and the panel.
    #[must_use]
    pub fn task_count(&self) -> usize {
        self.tasks.lock().unwrap().len()
    }

    /// Open or close the background-task list (#295 gap 2b).
    ///
    /// A no-op when nothing is detached: the key on a session with no live background child would
    /// open an empty panel, which is the dead-key class this tree bans (#145/T-50). The idle hint
    /// names the key only when there is a list to open, so the operator is never told about a key
    /// that does nothing.
    pub fn toggle_background_tasks(&self) {
        if self.background_row_total() == 0 {
            return;
        }
        {
            let mut open = self.background_list_open.lock().unwrap();
            *open = !*open;
        }
        self.clamp_background_selection();
        self.draw();
    }

    /// Whether the background-task panel is open (#295 gap 2b) — the key reader routes `Esc`
    /// through it, so the view the operator is reading closes instead of aborting a turn behind it.
    #[must_use]
    pub fn background_list_open(&self) -> bool {
        *self.background_list_open.lock().unwrap()
    }

    /// How many live rows the background-task list holds (#295 gap 2b): detached children plus
    /// #617 live monitor watches. `0` means "no list", which is what suppresses both the key hint
    /// and the panel.
    #[must_use]
    pub fn background_task_count(&self) -> usize {
        self.background_row_total()
    }

    /// The panel's rows in draw order (#617): detached children first, then live monitors, each
    /// group keeping its producer's order. One list, because the panel draws one list — and the
    /// selection index the stop key reads must address the same sequence the operator sees.
    #[must_use]
    pub fn background_panel_rows(&self) -> Vec<crate::BackgroundTaskRow> {
        let mut rows = self.background_rows.lock().unwrap().clone();
        rows.extend(self.monitor_rows.lock().unwrap().iter().cloned());
        rows
    }

    /// `background_panel_rows().len()`, read without cloning the rows — the toggle and the count
    /// only need the figure.
    fn background_row_total(&self) -> usize {
        self.background_rows.lock().unwrap().len() + self.monitor_rows.lock().unwrap().len()
    }

    /// #617: move the panel's selection by `delta`, wrapping at either end. A panel with no rows
    /// keeps the selection at 0, so the stop key can never address a row that is not there.
    pub fn background_move_selection(&self, delta: isize) {
        let total = self.background_row_total();
        let mut sel = self.background_selected.lock().unwrap();
        if total == 0 {
            *sel = 0;
            return;
        }
        let len = total as isize;
        let next = (*sel as isize + delta).rem_euclid(len);
        *sel = next as usize;
        drop(sel);
        self.draw();
    }

    /// Keep the selection inside the current row set (#617). Called whenever either producer's
    /// list changes: a watch that exits under an open panel must not leave the cursor past the
    /// end, where the stop key would address nothing.
    fn clamp_background_selection(&self) {
        let total = self.background_row_total();
        let mut sel = self.background_selected.lock().unwrap();
        if total == 0 {
            *sel = 0;
        } else if *sel >= total {
            *sel = total - 1;
        }
    }

    /// #617: the row the panel has selected, or `None` when the panel holds nothing. The key
    /// reader turns this into a stop request for exactly one background row.
    #[must_use]
    pub fn background_selected_row(&self) -> Option<crate::BackgroundTaskRow> {
        let rows = self.background_panel_rows();
        if rows.is_empty() {
            return None;
        }
        let sel = *self.background_selected.lock().unwrap();
        rows.get(sel.min(rows.len() - 1)).cloned()
    }

    /// Open or close the expand pager for the **last finished** card (#319). The transcript pager
    /// (`ctrl+o`) is a different view: this one is the tool's whole output, and chat never moves.
    pub fn toggle_card_pager(&self) {
        {
            let mut pager = self.card_pager.lock().unwrap();
            if pager.is_some() {
                *pager = None;
                *self.card_pager_scroll.lock().unwrap() = 0;
            } else if let Some(id) = self.last_finished_card.lock().unwrap().clone() {
                let card = self.finished_cards.lock().unwrap().get(&id).cloned();
                *pager = card;
                *self.card_pager_scroll.lock().unwrap() = 0;
            }
        }
        self.draw();
    }

    /// Whether the card pager is open (#319) — the key reader uses it to route Esc.
    #[must_use]
    pub fn card_pager_open(&self) -> bool {
        self.card_pager.lock().unwrap().is_some()
    }

    /// Flip whether the running children's raw tool calls are drawn under their rows (#472).
    ///
    /// The agent tree is compact by default: one line per child, so a busy child cannot repaint
    /// the pane into a flap. Expanding is an explicit opt-in to the raw command lines, which stay
    /// bounded to the newest two per child (they are a liveness cue, not a log).
    pub fn toggle_agent_detail(&self) {
        let mut expanded = self.agents_expanded.lock().unwrap();
        *expanded = !*expanded;
        drop(expanded);
        self.draw();
    }

    /// Whether the child tree is showing raw tool calls (#472) — the key reader reports the state
    /// it flipped to, and the render test pins the collapsed default.
    #[must_use]
    pub fn agent_detail_expanded(&self) -> bool {
        *self.agents_expanded.lock().unwrap()
    }

    /// Whether an agent transcript is on screen (#387) — the key reader routes Esc to main
    /// **before** the turn interrupt when this is true, so Esc always returns from any view.
    #[must_use]
    pub fn agent_view_open(&self) -> bool {
        matches!(*self.view.lock().unwrap(), View::Agent(_))
    }

    /// Cycle the view through the active-agent ring (#387): `main → agent 1 → … → agent n → main`
    /// for `delta > 0`, the reverse for `delta < 0`. A ring with no agents is a no-op.
    pub fn cycle_agent(&self, delta: isize) {
        // #772 §2: the ring is the background PANEL's list, every kind in it — an opened shell or
        // watch has to be reachable by the same chords that reach an agent, or a tail would be a
        // view the operator can only leave. Rows that open no view (no live agent, no output file)
        // are stepped over rather than landing on a blank pane.
        let mut ring: Vec<View> = self
            .background_panel_rows()
            .iter()
            .filter_map(|row| self.view_for_row(row))
            .collect();
        // The panel push is asynchronous, so a child's `AgentStarted` can land before the row that
        // would list it. The live agents are the authority on which are reachable: append any the
        // panel has not caught up with, so a spawning child is never briefly unreachable.
        let listed: std::collections::BTreeSet<String> = ring
            .iter()
            .filter_map(|v| match v {
                View::Agent(id) => Some(id.clone()),
                _ => None,
            })
            .collect();
        for agent in self.agent_rows.lock().unwrap().iter() {
            if !listed.contains(&agent.agent_id) {
                ring.push(View::Agent(agent.agent_id.clone()));
            }
        }
        let n = ring.len() as isize;
        if n == 0 {
            return;
        }
        // Where to step FROM: the current view's own place in the ring, or — from main, or from a
        // view that has gone — just off the near end, so a forward cycle enters at the top and a
        // backward at the end. Stepping off the far end lands on main.
        let current = self.view.lock().unwrap().clone();
        let from = ring
            .iter()
            .position(|v| *v == current)
            .map_or_else(|| if delta > 0 { -1 } else { n }, |i| i as isize);
        let at = from + delta.signum();
        let next = if (0..n).contains(&at) {
            ring[at as usize].clone()
        } else {
            // Wrapping off either end of the ring lands on main.
            View::Main
        };
        self.switch_view(next);
    }

    /// Return to main's transcript (#387) — `Esc` from any view. A no-op when already on main.
    pub fn to_main(&self) {
        self.switch_view(View::Main);
    }

    /// Open one agent's transcript (#387) — the mouse-click entry point. An id no longer in the
    /// live `agent_rows` (its row went away between the frame and the click) degrades to main.
    pub fn enter_agent(&self, id: &str) {
        let live = self
            .agent_rows
            .lock()
            .unwrap()
            .iter()
            .any(|agent| agent.agent_id == id);
        if live {
            self.switch_view(View::Agent(id.to_string()));
        } else {
            self.to_main();
        }
    }

    /// The spawn id whose activity-pane row is at terminal `row`, if any (#387). The table is
    /// rebuilt by the last frame, so it follows a resize or a new agent without extra bookkeeping.
    fn agent_at_row(&self, row: u16) -> Option<String> {
        self.agent_hit_rows
            .lock()
            .unwrap()
            .iter()
            .find(|(y, _)| *y == row)
            .map(|(_, id)| id.clone())
    }

    /// Move the transcript pane to `next`, carrying each view's own scroll/follow state (#387).
    fn switch_view(&self, next: View) {
        {
            let mut view = self.view.lock().unwrap();
            if *view == next {
                return;
            }
            let state = ViewState {
                scroll: *self.scroll_offset.lock().unwrap(),
                unseen: *self.unseen.lock().unwrap(),
                seen_version: *self.seen_version.lock().unwrap(),
            };
            let loaded = match &*view {
                View::Main => {
                    *self.main_state.lock().unwrap() = state;
                    Self::view_state_for(&next, |id| {
                        self.agent_transcripts
                            .lock()
                            .unwrap()
                            .get(id)
                            .map_or_else(ViewState::default, |t| t.state)
                    })
                }
                View::Agent(id) => {
                    if let Some(t) = self.agent_transcripts.lock().unwrap().get_mut(id) {
                        t.state = state;
                    }
                    match &next {
                        View::Main => *self.main_state.lock().unwrap(),
                        other => Self::view_state_for(other, |id| {
                            self.agent_transcripts
                                .lock()
                                .unwrap()
                                .get(id)
                                .map_or_else(ViewState::default, |t| t.state)
                        }),
                    }
                }
                // #772: a tail has no state of its own to save (its scroll rides the shared
                // fields, which the tail's own pane keeps), but the view LEFT FOR still restores
                // its own — otherwise cycling off a tail onto main or an agent would drop that
                // view's saved scroll back to the top.
                View::Tail(_) => match &next {
                    View::Main => *self.main_state.lock().unwrap(),
                    other => Self::view_state_for(other, |id| {
                        self.agent_transcripts
                            .lock()
                            .unwrap()
                            .get(id)
                            .map_or_else(ViewState::default, |t| t.state)
                    }),
                },
            };
            *self.scroll_offset.lock().unwrap() = loaded.scroll;
            *self.unseen.lock().unwrap() = loaded.unseen;
            *self.seen_version.lock().unwrap() = loaded.seen_version;
            // A selection's line indices mean the OLD conversation; carrying it would copy the
            // wrong rows. Switching views drops it.
            *self.selection.lock().unwrap() = None;
            *view = next;
        }
        self.draw();
    }

    /// The saved state a switch INTO `next` restores — an agent view's own, main's, or a tail's
    /// (which has none, #772). Taking the agent lookup as a closure keeps it out of the caller's
    /// borrow of `view`.
    fn view_state_for(next: &View, agent_state: impl Fn(&str) -> ViewState) -> ViewState {
        match next {
            View::Main => ViewState::default(),
            View::Agent(id) => agent_state(id),
            View::Tail(_) => ViewState::default(),
        }
    }

    /// The newest lines of a tail's output file, for the pane, with the version they were drawn
    /// from (#772 §2).
    ///
    /// Read from the END ([`TAIL_BYTES`]) so a long-running job stays cheap, lossily decoded (a
    /// shell writes arbitrary bytes, and one non-UTF-8 byte must not blank the pane), and cut to
    /// [`TAIL_LINES`]. A missing file is not an error: a job is spawned before it prints, so the
    /// view says it is waiting rather than showing nothing at all.
    ///
    /// The version is the file's byte count, which is what lets the pane's existing unseen-pill
    /// bookkeeping notice that output arrived while the view is pinned — the same mechanism an
    /// agent transcript's own version drives.
    fn tail_lines(&self, tail: &TailView) -> (Vec<Line<'static>>, u64) {
        let theme = self.theme.lock().unwrap().clone();
        let body = Style::default().fg(theme.resolve(Token::StatusText));
        let dim = Style::default().fg(theme.resolve(Token::DimDetail));
        let Some(path) = tail.output_path.as_ref() else {
            return (
                vec![Line::from(Span::styled(
                    "(this row has no output file)",
                    dim,
                ))],
                0,
            );
        };
        let read = (|| -> std::io::Result<Vec<u8>> {
            let mut file = std::fs::File::open(path)?;
            let len = file.metadata()?.len();
            if len > TAIL_BYTES {
                file.seek(std::io::SeekFrom::End(-(TAIL_BYTES as i64)))?;
            }
            let mut buf = Vec::new();
            file.read_to_end(&mut buf)?;
            Ok(buf)
        })();
        let bytes = match read {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return (
                    vec![Line::from(Span::styled("(waiting for output)", dim))],
                    0,
                );
            }
            Err(err) => {
                return (
                    vec![Line::from(Span::styled(
                        format!("(cannot read output: {err})"),
                        dim,
                    ))],
                    0,
                );
            }
        };
        let version = bytes.len() as u64;
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<&str> = text.lines().collect();
        if lines.len() > TAIL_LINES {
            lines.drain(..lines.len() - TAIL_LINES);
        }
        (
            lines
                .into_iter()
                .map(|line| Line::from(Span::styled(line.to_string(), body)))
                .collect(),
            version,
        )
    }

    /// Open the row the background panel has selected (#772 §2) — `Enter` on the panel.
    ///
    /// The row's kind decides the view: an agent row reuses the #387 transcript, a shell or a
    /// monitor opens a tail of the file its producer already writes. A bare `child` row — the
    /// umbrella kind a producer that cannot tell the two apart sends, and what an empty kind reads
    /// as — falls back on what the row actually has: a live agent id gets its transcript, a row
    /// with an output file gets a tail, and a row with neither opens nothing rather than an empty
    /// pane (the dead-key class, #145/T-50). The panel closes on the way out, so `Esc` afterwards
    /// returns to the transcript and not to a list the operator has already chosen from.
    pub fn open_background_row(&self) {
        if !self.background_list_open() {
            return;
        }
        let Some(row) = self.background_selected_row() else {
            return;
        };
        let Some(next) = self.view_for_row(&row) else {
            return;
        };
        *self.background_list_open.lock().unwrap() = false;
        self.switch_view(next);
    }

    /// The view a background row opens, by its kind (#772 §2), or `None` when it opens nothing.
    ///
    /// The ONE row→view mapping — used by `Enter` and by the cycle chords, so the two cannot
    /// disagree about what a row is. An agent row is its #387 transcript, a shell or a monitor a
    /// tail of the file its producer writes, and a bare `child` row falls back on what it actually
    /// has: a live agent id gets its transcript, a row with an output file gets a tail, and a row
    /// with neither opens nothing rather than an empty pane (the dead-key class, #145/T-50).
    fn view_for_row(&self, row: &crate::BackgroundTaskRow) -> Option<View> {
        let tail = |kind: &str| {
            View::Tail(Box::new(TailView {
                id: row.id.clone(),
                kind: kind.to_string(),
                label: row.label.clone(),
                output_path: row.output_path.clone(),
            }))
        };
        let live = || {
            self.agent_rows
                .lock()
                .unwrap()
                .iter()
                .any(|agent| agent.agent_id == row.id)
        };
        if row.is_agent() {
            live().then(|| View::Agent(row.id.clone()))
        } else if row.is_shell() {
            Some(tail(crate::KIND_SHELL))
        } else if row.is_monitor() {
            Some(tail(crate::KIND_MONITOR))
        } else if row.is_watch() {
            Some(tail(crate::KIND_WATCH))
        } else if live() {
            Some(View::Agent(row.id.clone()))
        } else {
            row.output_path.as_ref().map(|_| tail(crate::KIND_SHELL))
        }
    }

    /// Where `view` sits in the background panel's row list (#772 §2), when it is one of those
    /// rows — the cycle chords step from here, so they walk **every** kind and not only agents.
    ///
    /// An agent view is found by its spawn id, a tail by its row id. `None` means the view is not a
    /// row of the list (main, or a row that has gone); a cycle then enters at one end of it.
    fn row_position_for_view(&self, view: &View) -> Option<usize> {
        let id = match view {
            View::Main => return None,
            View::Agent(id) => id,
            View::Tail(tail) => &tail.id,
        };
        self.background_panel_rows()
            .iter()
            .position(|row| &row.id == id)
    }

    /// Whether a background row's live tail is on screen (#772 §2) — the key reader routes `Esc`
    /// through it, and the idle loop keeps repainting while one is open.
    #[must_use]
    pub fn tail_view_open(&self) -> bool {
        matches!(*self.view.lock().unwrap(), View::Tail(_))
    }

    /// The tail view's header (#772 §2): which kind, its label, and how to get back.
    ///
    /// Read from the live keymap like the agent header (T-50), so a rebound `Esc` is named under
    /// its real key. A row that has since vanished keeps its tail — the file is still the last
    /// thing the job wrote, which is exactly what an operator opens the row to read — so this
    /// never falls back to main's chrome.
    fn tail_header(&self) -> String {
        let view = self.view.lock().unwrap().clone();
        let View::Tail(tail) = &view else {
            return self.header.lock().unwrap().clone();
        };
        let esc = self
            .keymap
            .lock()
            .unwrap()
            .composer_binding(ComposerKey::Interrupt)
            .map_or_else(String::new, |k| k.label());
        // The count of rows in the same list, so the operator knows where this one sits — the
        // cycle chords walk that list.
        let total = self.background_row_total();
        let at = self.row_position_for_view(&view).map_or(0, |i| i + 1);
        let next = self
            .keymap
            .lock()
            .unwrap()
            .composer_binding(ComposerKey::NextAgent)
            .map_or_else(String::new, |k| k.label());
        let prev = self
            .keymap
            .lock()
            .unwrap()
            .composer_binding(ComposerKey::PrevAgent)
            .map_or_else(String::new, |k| k.label());
        let follows = if tail.output_path.is_some() {
            "tail"
        } else {
            "no output file"
        };
        format!(
            "{} {at}/{total} \u{b7} {} \u{b7} {follows} \u{b7} {next}/{prev} cycle \u{b7} {esc} main",
            tail.kind, tail.label,
        )
    }

    /// The agent view's header (#387): which agent, of how many, what it is doing, and the live
    /// keys that move on. Read from the live keymap so a rebound key never advertises a dead one
    /// (T-50). Falls back to main's chrome if the id has vanished.
    fn agent_header(&self, id: &str) -> String {
        let agents = self.agent_rows.lock().unwrap().clone();
        let Some(index) = agents.iter().position(|a| a.agent_id == id) else {
            return self.header.lock().unwrap().clone();
        };
        let agent = &agents[index];
        // #295 U3, one layer out: the join knows why a child failed, so name the cause instead
        // of drawing a bare `failed`. The same discipline the status row already keeps — the
        // verdict word is replaced by the sentence when the sentence exists, and the header of a
        // healthy or still-running child is byte-identical to before.
        let state = match agent.finished {
            // #433: the loop stopped but the outcome has not landed yet — neither "running" nor a
            // verdict the renderer is not entitled to give.
            None if agent.settled => "wrapping up",
            None => "running",
            Some(true) => "done",
            Some(false) => agent.fail_detail.as_deref().unwrap_or("failed"),
        };
        let keymap = self.keymap.lock().unwrap();
        // #387 live shape: name EVERY chord for the cycle, not only the primary — a terminal that
        // swallows `shift+↓` must still show the operator the chord that works (ctrl+↓).
        let cycle_label = |action: ComposerKey| {
            let keys = keymap.composer_bindings(action);
            if keys.len() > 1 {
                format!(
                    "{} ({})",
                    keys[0].label(),
                    keys[1..]
                        .iter()
                        .map(|k| k.label())
                        .collect::<Vec<_>>()
                        .join("/")
                )
            } else {
                keys.first().map_or_else(String::new, |k| k.label())
            }
        };
        let next = cycle_label(ComposerKey::NextAgent);
        let prev = cycle_label(ComposerKey::PrevAgent);
        let esc = keymap
            .composer_binding(ComposerKey::Interrupt)
            .map_or_else(String::new, |k| k.label());
        format!(
            "agent {}/{n} \u{b7} {} \u{b7} {} \u{b7} {} tools \u{b7} {state} \u{b7} {next}/{prev} \
             cycle \u{b7} {esc} main \u{b7} input goes to main",
            index + 1,
            agent.kind,
            agent.label,
            agent.tools,
            n = agents.len(),
        )
    }

    /// The pinned activity pane's rows (#319): running tool cards, then the sub-agent tree, plus
    /// each agent row's index within the returned lines (#387). Empty between tools, so the
    /// transcript recovers the rows instead of leaving a gap.
    fn activity_lines(&self, width: u16) -> (Vec<Line<'static>>, Vec<(usize, String)>) {
        let cards = self.tool_cards.lock().unwrap().clone();
        let agents = self.agent_rows.lock().unwrap().clone();
        if cards.is_empty() && agents.is_empty() {
            return (Vec::new(), Vec::new());
        }
        // #472: read once, so every row in this frame agrees on whether the raw child calls are
        // shown (a per-row read could split the tree across a toggle mid-frame).
        let expanded = *self.agents_expanded.lock().unwrap();
        let theme = self.theme.lock().unwrap().clone();
        let bg = (!theme.is_mono()).then(|| theme.resolve(Token::CardBg));
        let with_bg = |style: Style| match bg {
            Some(bg) => style.bg(bg),
            None => style,
        };
        let dim = with_bg(Style::default().fg(theme.resolve(Token::DimDetail)));
        let body = with_bg(Style::default().fg(theme.resolve(Token::StatusText)));
        let accent = with_bg(Style::default().fg(theme.resolve(Token::SpeakerJack)));
        let plain = Style::default().fg(theme.resolve(Token::StatusText));
        let success = Style::default().fg(theme.resolve(Token::Success));
        let failure = Style::default().fg(theme.resolve(Token::Error));
        let w = width.max(20) as usize;
        // Tail rows sit behind the card's `│ ` lead, so they fold at the pane width minus it
        // (#319). Folding here, rather than letting the pane clip, is what keeps a long output
        // line readable instead of guillotined at the right edge.
        // #832: the payload width is the pane width less the vertical lead AND the closing cell,
        // so a folded row is lead + payload + cell and lands exactly on `w`. The closing cell is
        // drawn by `body_row` below: the old `inner = w - 2` ran every body row to the pane edge
        // with padding and left the right frame cell OPEN — that open edge is the "border is
        // missing" the operator reported, and it only became obvious once the divider made a body
        // row's right end visible.
        let inner = w.saturating_sub(3);
        let row = |text: String, style: Style| -> Line<'static> {
            let used = text.chars().count();
            let mut spans = vec![Span::styled(text, style)];
            if used < w {
                spans.push(Span::styled(
                    " ".repeat(w - used),
                    with_bg(Style::default()),
                ));
            }
            Line::from(spans)
        };
        // A BODY row: the lead, the payload padded out to `inner`, then the closing cell, so the
        // verticals sit under the corners and the frame runs unbroken down the card.
        let body_row = |text: String, style: Style| -> Line<'static> {
            let pad = inner.saturating_sub(text.chars().count());
            Line::from(vec![
                Span::styled(format!("\u{2502} {text}"), style),
                Span::styled(" ".repeat(pad), with_bg(Style::default())),
                Span::styled("\u{2502}", dim),
            ])
        };
        // #832: the command keeps its line breaks and folds inside the box, capped by a marker
        // that names the live expand key. The cap is what stops a trailing heredoc from pushing
        // the output tail out of the pane. Each card is still built as one whole block, so the
        // budget below can drop a card but never split one: both rules travel with their body.
        let expand_key = self
            .keymap
            .lock()
            .unwrap()
            .composer_binding(ComposerKey::ToggleTranscript)
            .map(|key| key.label());
        let mut blocks: Vec<Vec<Line<'static>>> = Vec::with_capacity(cards.len());
        for card in &cards {
            let rule = "\u{2500}".repeat(w.saturating_sub(2));
            let elapsed = card.started.elapsed();
            // #766: the same `. o °` breath as the status row, so the card's mark and the row's
            // agree instead of carrying a second, hand-copied frame set that could drift — and so
            // reduced motion freezes both from one decision (`spinner_mark`).
            let stamp = format!(
                "{} {:.0}s",
                crate::status::spinner_mark(elapsed.as_millis() as u64),
                elapsed.as_secs_f64()
            );
            let mut block: Vec<Line<'static>> =
                Vec::with_capacity(CARD_CHROME + CARD_CMD_MAX + CARD_TAIL);
            block.push(row(format!("\u{256d}{rule}\u{256e}"), dim));
            for (text, is_hint) in card_command(&card.summary, inner, &stamp, expand_key.as_deref())
            {
                let style = if is_hint { dim } else { accent };
                block.push(body_row(text, style));
            }
            // #832: the output is its OWN section, opened by a labelled rule so the operator can
            // see where the command ends and the output begins. The label is glyphs plus the same
            // `dim` the border rows use, so it still reads on a mono/NO_COLOR frame. `\u{251c}`/`\u{2524}`
            // sit ON the frame columns, so the outer frame stays unbroken through the divider.
            //
            // Drawn only when there IS output: a bar under the command with nothing after it would
            // be a frame with nothing to divide and re-introduce the invented blank row #832
            // removed. The bar's payload is `w - 2`, exactly `rule`'s, so `\u{251c}`/`\u{2524}` land on
            // the frame columns and the divider row is the same width as the rules above and below.
            let tail = card_tail(&card.full, inner);
            if !tail.is_empty() {
                let span = w.saturating_sub(2);
                let label: String = " output ".chars().take(span).collect();
                let bar = format!(
                    "\u{2500}\u{2500}{label}{}",
                    "\u{2500}".repeat(span.saturating_sub(label.chars().count() + 2))
                );
                block.push(row(format!("\u{251c}{bar}\u{2524}"), dim));
            }
            for text in tail {
                block.push(body_row(text, body));
            }
            block.push(row(format!("\u{2570}{rule}\u{256f}"), dim));
            blocks.push(block);
        }
        let mut out: Vec<Line<'static>> = Vec::new();
        // #387: the index of each agent's own row WITHIN `out`, paired with its spawn id. This
        // function both builds the rows and records where it put them, so the click table can
        // never drift from what is drawn (there is no second layout pass to keep in sync).
        let mut agent_rows_at: Vec<(usize, String)> = Vec::new();
        if !agents.is_empty() {
            // #387: a FINISHED agent keeps its own row instead of collapsing to one summary line,
            // so it stays clickable and cycleable until the next user turn. Child call rows are a
            // liveness cue and end with the run.
            for agent in &agents {
                // #433: a settled child is drawn without the live mark — its loop has stopped. The
                // dot is neutral, not a verdict: ✔/✘ still comes from `AgentFinished`.
                let dim = Style::default().fg(theme.resolve(Token::DimDetail));
                let (mark, style) = match agent.finished {
                    None if agent.settled => (
                        format!(
                            "\u{b7} {:.0}s \u{b7} {} tools",
                            agent.elapsed_secs(),
                            agent.tools
                        ),
                        dim,
                    ),
                    None => (
                        format!(
                            "\u{2596} {:.0}s \u{b7} {} tools",
                            agent.elapsed_secs(),
                            agent.tools
                        ),
                        plain,
                    ),
                    Some(true) => (
                        format!(
                            "\u{2714} {:.0}s \u{b7} {} tools",
                            agent.elapsed_secs(),
                            agent.tools
                        ),
                        success,
                    ),
                    Some(false) => (
                        format!(
                            "\u{2718} {:.0}s \u{b7} {} tools",
                            agent.elapsed_secs(),
                            agent.tools
                        ),
                        failure,
                    ),
                };
                agent_rows_at.push((out.len(), agent.agent_id.clone()));
                out.push(Line::from(vec![
                    Span::styled("\u{21e2} agent:", plain),
                    Span::styled(agent.kind.clone(), plain),
                    Span::styled(format!(" \"{}\"   {mark}", agent.label), style),
                ]));
                // #472: the raw child tool calls are drawn ONLY on an explicit expand. A busy
                // child emits `AgentToolCall` several times a second, and each of these rows is a
                // full-width command line, so drawing them unconditionally is what made the pane
                // flap (the issue's screen shows two such lines per child). Collapsed, this child
                // contributes exactly ONE stable row whose only moving parts are the spinner and
                // the whole-second clock — the acceptance criterion is that the main view changes
                // at most once per second outside the spinner glyph.
                if expanded && agent.finished.is_none() && !agent.settled {
                    for (i, child) in agent.children.iter().enumerate() {
                        let branch = if i + 1 == agent.children.len() {
                            "\u{2514}\u{2500}"
                        } else {
                            "\u{251c}\u{2500}"
                        };
                        out.push(Line::from(Span::styled(
                            format!("  {branch} {child}"),
                            Style::default().fg(theme.resolve(Token::DimDetail)),
                        )));
                    }
                }
            }
        }
        // #371: a live sub-agent has a stop key, and the listing must name it (T-50: read from the
        // LIVE keymap, so a rebound key is advertised under its new name and an unbound action
        // leaves no dead hint). Background children are the ones the key stops; a foreground
        // child is already ended by the turn's own Esc/Ctrl-C.
        // #433: a settled child has nothing left to stop, so it does not keep the stop hint up.
        let stop_key = if agents
            .iter()
            .any(|agent| agent.finished.is_none() && !agent.settled)
        {
            self.keymap
                .lock()
                .unwrap()
                .composer_binding(ComposerKey::StopAgents)
        } else {
            None
        };
        if let Some(key) = stop_key {
            out.push(Line::from(Span::styled(
                format!("{} stop background agents", key.label()),
                dim,
            )));
        }
        // #472: the child tree is collapsed by default, so the key that expands it must be
        // advertised — otherwise the raw commands would be reachable only by knowing the chord.
        // Read from the LIVE table (T-50) like the stop hint beside it, so a rebound key is
        // advertised under its new name and an unbound action leaves no dead hint. Only offered
        // when at least one child is actually running: with nothing collapsed there is nothing to
        // expand, and the hint would name a no-op.
        let any_live = agents
            .iter()
            .any(|agent| agent.finished.is_none() && !agent.settled);
        let detail_key = any_live
            .then(|| {
                self.keymap
                    .lock()
                    .unwrap()
                    .composer_binding(ComposerKey::ToggleAgentDetail)
            })
            .flatten();
        if let Some(key) = detail_key {
            let what = if expanded { "hide" } else { "show" };
            out.push(Line::from(Span::styled(
                format!("{} {what} agent commands", key.label()),
                dim,
            )));
        }
        let cap = ACTIVITY_MAX as usize;
        // The pane's total is capped (#319). `out` holds the agent tree at this point and is
        // pinned above the composer, so it keeps its rows unless it would fill the pane alone.
        out.truncate(cap);
        // A row the cap cut away has no cell to click, so it must not stay in the hit table.
        agent_rows_at.retain(|(index, _)| *index < out.len());
        if blocks.is_empty() {
            return (out, agent_rows_at);
        }
        // Rows are spent on whole cards only, newest first: the tool the operator is watching
        // gets its fixed-height body. An older LIVE card degrades to its one-line call header
        // rather than to nothing, so a second in-flight call is never invisible. Nothing here
        // can split a frame, which is how the old flat truncate left a card unclosed.
        let mut avail = cap - out.len();
        let mut full = 0;
        // #832: a block is no longer a fixed height (its command may take several rows), so each
        // is measured. A block that does not fit is not started, which keeps a frame whole.
        for block in blocks.iter().rev() {
            let height = block.len();
            if avail >= height {
                avail -= height;
                full += 1;
            } else {
                break;
            }
        }
        let older = blocks.len() - full;
        let compact = older.min(avail);
        let mut merged: Vec<Line<'static>> = Vec::new();
        for (i, block) in blocks.into_iter().enumerate() {
            if i >= older {
                merged.extend(block);
            } else if i >= older - compact {
                let elapsed = cards[i].started.elapsed();
                let stamp = format!(
                    "{} {:.0}s",
                    crate::status::spinner_mark(elapsed.as_millis() as u64),
                    elapsed.as_secs_f64()
                );
                let head = cards[i].summary.lines().next().unwrap_or("");
                merged.push(row(
                    format!("\u{2502} {}", fold_one_command(head, inner, &stamp)),
                    accent,
                ));
            }
        }
        // Cards are drawn ABOVE the agent tree, so each recorded index shifts by the card block's
        // height to become the row within the finished pane.
        let out_start = merged.len();
        merged.extend(out);
        for (index, _) in &mut agent_rows_at {
            *index += out_start;
        }
        (merged, agent_rows_at)
    }

    fn set_status(&self, status: impl Into<String>) {
        *self.status.lock().unwrap() = status.into();
    }

    /// The transcript rows as the **full-detail** view draws them (#336, #358): every finished tool
    /// block's collapsed footprint (`start`/`len`) is replaced by its expanded rows, and every
    /// reasoning block by its full text. The stored transcript is never mutated, so closing the
    /// view restores the collapsed shape and the session log is untouched.
    fn expanded_transcript(&self, transcript: &[Line<'static>]) -> Vec<Line<'static>> {
        let theme = self.theme.lock().unwrap().clone();
        // Lock order matches `splice_block`: reasoning, then runs, then the transcript (passed in).
        let thoughts = self.thinking_blocks.lock().unwrap();
        let runs = self.tool_runs.lock().unwrap();
        // #685: a notice's FULL message is kept for exactly this view — the default row carries the
        // shortened form, and the operator must still be able to reach the path or id it hid.
        let notes = self.notice_blocks.lock().unwrap();
        if runs.is_empty() && thoughts.is_empty() && notes.is_empty() {
            return transcript.to_vec();
        }
        // Both collapsible tables splice their FULL form: a run every member's header and body, a
        // reasoning block its complete text. Merged by start row, because a turn interleaves them.
        let mut pieces: Vec<(usize, usize, Vec<Line<'static>>)> = Vec::new();
        for block in thoughts.iter() {
            pieces.push((
                block.start,
                block.start + block.len,
                thinking_lines(&block.text, false, &theme, block.elapsed),
            ));
        }
        for run in runs.iter() {
            pieces.push((run.start, run.start + run.len, run.full.clone()));
        }
        for note in notes.iter() {
            // Same dim ink as the live row, so the detail reads as the same notice, unshortened.
            let style = Style::default().fg(theme.resolve(Token::DimDetail));
            // #757: a block notice restores ONE ROW PER LINE, the same shape the live rows took.
            // A one-row notice still restores its single unshortened line, which is what keeps the
            // path or uuid the default view hid reachable (#685).
            let mut rows: Vec<Line<'static>> = note
                .full
                .lines()
                .map(|line| Line::from(Span::styled(note_text(theme.is_irc(), line), style)))
                .collect();
            if rows.is_empty() {
                rows.push(Line::from(Span::styled(
                    note_text(theme.is_irc(), ""),
                    style,
                )));
            }
            pieces.push((note.start, note.start + note.len, rows));
        }
        pieces.sort_by_key(|(start, _, _)| *start);
        let mut out: Vec<Line<'static>> = Vec::with_capacity(transcript.len());
        let mut cursor = 0usize;
        for (start, end, rows) in pieces {
            if start < cursor || end > transcript.len() {
                continue;
            }
            out.extend(transcript[cursor..start].iter().cloned());
            out.extend(rows);
            cursor = end;
        }
        out.extend(transcript[cursor..].iter().cloned());
        out
    }

    /// #584: the column budget an answer row may consume before it must break.
    ///
    /// `min(ROW_WRAP, pane inner width - gutter)`. The constant alone was not enough: `ROW_WRAP` is
    /// 96 and an 80-column pane leaves ~78 cells of content, so a 96-cell fold row soft-wrapped
    /// again inside the `Paragraph` and was cut mid-word at column 80 — the very defect the fold is
    /// meant to remove, and unreachable by any word-aware rule while the budget exceeded the pane.
    /// The constant is kept as an upper bound rather than replaced, so a wide pane keeps breaking
    /// where it always did and only a narrow one folds sooner.
    ///
    /// `ROW_WRAP` when no frame has drawn yet (`answer_width == 0`): unit tests and headless paths
    /// render before any terminal exists and must keep today's single-constant behaviour rather than
    /// folding every row to nothing.
    fn answer_fold_budget(&self) -> usize {
        let width = *self.answer_width.lock().unwrap() as usize;
        if width == 0 {
            return tool_render::ROW_WRAP;
        }
        // A degenerate pane (width <= the gutter) would otherwise underflow; one cell is the
        // smallest budget that still makes progress.
        width
            .saturating_sub(JACK_GUTTER_WIDTH)
            .clamp(1, tool_render::ROW_WRAP)
    }

    /// Record the transcript pane's inner width as last drawn (#584), so the NEXT answer is folded
    /// at a budget that fits inside it. Written from the draw path, once per frame, before anything
    /// reads it.
    fn note_answer_width(&self, width: u16) {
        let mut w = self.answer_width.lock().unwrap();
        if *w != width {
            *w = width;
        }
    }

    /// The transcript pane's inner width as last drawn (#584), for a producer that must fit a row
    /// to the pane rather than to a constant — the `/agents`-style listings (#796) size their
    /// description column against it.
    ///
    /// Zero before the first frame; a caller treats that as "unknown" and falls back to its own
    /// default, exactly as [`Self::answer_fold_budget`] does.
    #[must_use]
    pub fn pane_width(&self) -> u16 {
        *self.answer_width.lock().unwrap()
    }

    /// #692: the transcript and fold tables for this frame, shared rather than copied.
    ///
    /// `draw` used to deep-clone both tables on EVERY frame and then paint only the visible
    /// window. On a long-lived lane that is the whole conversation copied several times a second
    /// for nothing: a frame that changed no rows still paid O(history), which is the per-frame cost
    /// the issue measures. Every mutation bumps [`TuiUi::transcript_version`], so the clone is only
    /// paid when the content actually moved; otherwise the previous snapshot is reused by bumping a
    /// refcount. The lock order is the file's usual one — version, then transcript, then folds.
    fn snapshot(&self) -> (Arc<Vec<Line<'static>>>, Arc<Vec<FoldKind>>) {
        let version = *self.transcript_version.lock().unwrap();
        if let Some((cached, rows, folds)) = self.snapshot.lock().unwrap().as_ref() {
            if *cached == version {
                return (Arc::clone(rows), Arc::clone(folds));
            }
        }
        let (rows, folds) = {
            let rows = self.transcript.lock().unwrap();
            let folds = self.fold_rows.lock().unwrap();
            (Arc::new(rows.clone()), Arc::new(folds.clone()))
        };
        *self.snapshot.lock().unwrap() = Some((version, Arc::clone(&rows), Arc::clone(&folds)));
        (rows, folds)
    }

    /// The per-line wrapped heights at `width`, rebuilt only when the transcript (its version) or
    /// the pane width changed (T-20/T-22).
    ///
    /// #478: a version bump alone used to mean a FULL rebuild, and every streaming delta bumps the
    /// version — so during a turn this re-wrapped the entire conversation on every frame, the one
    /// case where the history is longest and the frames are most frequent. It now reuses the
    /// leading run of heights that [`TuiUi::bump_transcript_from`] /
    /// [`TuiUi::bump_transcript_append`] proved untouched and re-wraps only the changed suffix, so
    /// the per-frame cost tracks what changed rather than how long the conversation is.
    fn heights(&self, width: u16) -> Vec<u16> {
        let width = width.max(1);
        let version = *self.transcript_version.lock().unwrap();
        if *self.heights_key.lock().unwrap() == (version, width) {
            return self.line_heights.lock().unwrap().clone();
        }
        // Where the still-valid prefix ends, and how many rows there are. Each guard is taken and
        // released on its own, matching the rest of this file's lock discipline — nothing here is
        // ever nested inside the transcript guard.
        let cached_len = self.line_heights.lock().unwrap().len();
        let (valid_width, valid_prefix) = *self.heights_valid.lock().unwrap();
        let len = self.transcript.lock().unwrap().len();
        // Reuse the cached prefix only when it was measured at THIS width and still fits the
        // transcript. Anything else (a resize, a wholesale edit) starts from zero.
        let mut start = if valid_width == width {
            valid_prefix.min(len)
        } else {
            0
        };
        // Defensive: a prefix the table cannot back is not reusable.
        if cached_len < start {
            start = 0;
        }
        // Measure only the changed suffix, outside every lock.
        let tail: Vec<u16> = {
            let transcript = self.transcript.lock().unwrap();
            transcript[start..]
                .iter()
                .map(|line| {
                    #[cfg(test)]
                    self.heights_measured.fetch_add(1, Ordering::Relaxed);
                    wrapped_height(line, width)
                })
                .collect()
        };
        let heights = {
            let mut heights = self.line_heights.lock().unwrap();
            heights.truncate(start);
            heights.extend(tail);
            heights.clone()
        };
        *self.heights_key.lock().unwrap() = (version, width);
        *self.heights_valid.lock().unwrap() = (width, len);
        heights
    }

    /// Redraw the frame: transcript pane (`Min(1)`) above a one-line status bar, with the
    /// pending permission dialog (#75) drawn as a centered overlay when one is open.
    fn draw(&self) {
        // #809: a `crossterm_quiet` renderer is attached but blank until `first_frame`, so the
        // launch can resolve the theme first. Every redraw that arrives before it (setting the
        // header, the theme, the rendition — all of which `draw`) stays off screen, which is what
        // keeps the default palette from flashing.
        if !self.frame_live.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        // #771: advance the one-time tip cursor for THIS frame before anything can return early.
        // Doing it here (not in the shortcut-view draws) means the tips still cycle when a pager
        // or the full transcript is up, so a hold always expires and a tip can never stick.
        self.advance_tip();
        // #478: pay any deferred in-flight re-render BEFORE the terminal lock and before the
        // transcript is read, so this frame carries the text every held delta left in the buffer
        // and the render cost is paid once per frame instead of once per delta.
        self.flush_stream_render();
        let mut term = self.terminal.lock().unwrap();
        // #387: the transcript pane renders the ACTIVE view. Main's rows are the default; an agent
        // view renders that agent's own captured lines. A selected id that has vanished falls back
        // to main (the key reader also resets the view on the next turn).
        let view = self.view.lock().unwrap().clone();
        let agent_lines = match &view {
            View::Agent(id) => self
                .agent_transcripts
                .lock()
                .unwrap()
                .get(id)
                .map(|t| (t.lines.clone(), t.version)),
            View::Main | View::Tail(_) => None,
        };
        // #772 §2: a tail view is not a conversation — it is the newest lines of the file the row's
        // producer writes, read here so the pane, its scroll and its pill are the SAME machinery
        // main and an agent use (the offset is absolute rows over the wrapped text).
        let tail_view = match &view {
            View::Tail(tail) => Some(self.tail_lines(tail)),
            _ => None,
        };
        // #692: main's rows come from the version-keyed snapshot, so a frame that changed nothing
        // reuses the previous tables instead of copying the whole history. An agent view keeps its
        // own captured lines and no folds. #295/U8: the fold table is read in lockstep with
        // whichever rows it belongs to.
        let (transcript, fold_rows, agent_version) = match agent_lines {
            Some((lines, version)) => (Arc::new(lines), Arc::new(Vec::new()), Some(version)),
            None => match tail_view {
                Some((lines, version)) => (Arc::new(lines), Arc::new(Vec::new()), Some(version)),
                None => {
                    let (rows, folds) = self.snapshot();
                    (rows, folds, None)
                }
            },
        };
        let status = self.status.lock().unwrap().clone();
        let working = *self.working.lock().unwrap();
        // #767: read here, in the same frame snapshot as `working`, so the row and the flag that
        // qualifies it can never be one frame apart.
        let waiting_for_you = *self.waiting_for_you.lock().unwrap();
        let theme = self.theme.lock().unwrap().clone();
        let dialog = self.pending_dialog.lock().unwrap().clone();
        let selected = *self.dialog_selected.lock().unwrap();
        let rewind = self.pending_rewind.lock().unwrap().clone();
        let rewind_selected = *self.rewind_selected.lock().unwrap();
        let question = self.pending_question.lock().unwrap().clone();
        let mode_confirm = self.pending_mode_confirm.lock().unwrap().clone();
        let mode_confirm_selected = *self.mode_confirm_selected.lock().unwrap();
        let model_picker = self.pending_model.lock().unwrap().clone();
        let model_selected = *self.model_selected.lock().unwrap();
        let session_picker = self.pending_session.lock().unwrap().clone();
        let session_selected = *self.session_selected.lock().unwrap();
        // #847: the menu owns the WHOLE frame, so it is measured against the pane, not a card
        // width. Read here beside the other overlay state so a frame carries one consistent view.
        // `f` only exists inside `term.draw` below, so the width comes from the terminal; a failed
        // size read falls back to the 80-column default every other surface assumes.
        let pane_width = term.size().map_or(80, |size| size.width) as usize;
        let menu_lines = self.menu_lines(pane_width);
        let composer = self.composer.lock().unwrap().clone();
        // #513: until the key reader is live the composer is inert — neither the prompt nor the
        // idle key hints may claim the screen is ready to type into.
        let input_live = *self.input_live.lock().unwrap();
        let transcript_screen = *self.transcript_screen.lock().unwrap();
        // #472: a frame painted FOR a child update keeps the diff and does NOT erase. An idle lead
        // is idle for the whole life of its children, so the `working.is_none()` test below was
        // true for every child event — a busy child erased and fully repainted the surface several
        // times a second. Two things followed: the repaint is what read as flapping, and a reader
        // sampling the tty could catch the clear before the repaint landed, which is the issue's
        // "one read came back completely empty".
        //
        // #440 (reopened): dropping the erase on child frames was right about the FLAPPING and
        // wrong about the guarantee. A child-update frame has nothing to erase that the previous
        // frame did not, but a stray write from outside the renderer corrupts cells the diff
        // believes are correct — and an idle lead never draws a non-child frame while its children
        // run, so nothing repainted those cells for the whole run. That is the reported state. So
        // the erase is CAPPED BY A CADENCE, not dropped: consecutive child frames keep the diff,
        // and a child frame at least `ERASE_CADENCE` after the last erase takes the full clear.
        // A stray fragment then cannot outlive ~1 s even on a busy child, and clears are rare
        // enough (≤1/s) that the pane does not flap.
        let child_frame = std::mem::take(&mut *self.child_frame.lock().unwrap());
        // A child frame erases only once the cadence has elapsed. `None` (nothing erased yet) is
        // NOT an idle lead's normal state — `new` paints through `draw` — so it is treated as
        // "cadence expired" rather than special-cased: the frame that follows a panic-recovered
        // renderer is better off erasing than relying on a stale screen.
        let cadence_expired = {
            let last_erase = self.last_erase.lock().unwrap();
            match *last_erase {
                None => true,
                Some(at) => at.elapsed() >= Self::ERASE_CADENCE,
            }
        };
        let erase = working.is_none() && (!child_frame || cadence_expired);
        if erase {
            *self.last_erase.lock().unwrap() = Some(Instant::now());
        }
        let deferred_erase = erase && self.idle_erase.is_some();
        if let (true, Some(writer)) = (deferred_erase, &self.idle_erase) {
            writer.begin();
        }
        if erase {
            #[cfg(test)]
            self.idle_erases.fetch_add(1, Ordering::Relaxed);
            let _ = term.clear();
        }
        let _ = term.draw(|f| {
            // T-44: the full-screen transcript scrollback view. When on, the transcript fills the
            // whole frame — the prompt screen's header, composer and status rows are hidden — so a
            // long history can be read back without the prompt in the way. The SAME `scroll_offset`
            // offset drives this view as the prompt screen's pane, so PgUp/PgDn and Home/End keep
            // scrolling here. A pending dialog/rewind is still drawn over it, so a decision the user
            // is mid-answer on is never hidden.
            if transcript_screen {
                // T-50: the close key comes from the LIVE table, as the footer's `expand` hint
                // already does. A rebound `toggle-transcript` must be named under its new key,
                // and an unbound one must not leave a `ctrl+o` on the frame that cannot honour it.
                let close = self
                    .keymap
                    .lock()
                    .unwrap()
                    .composer_binding(ComposerKey::ToggleTranscript)
                    .map_or_else(String::new, |key| {
                        format!(" \u{b7} {} to close", key.label())
                    });
                let block = Block::default()
                    .borders(Borders::ALL)
                    .title(format!("transcript{close}"));
                let inner = block.inner(f.area());
                // #336: the full-detail view is where a finished tool's output is EXPANDED; the
                // prompt screen keeps the collapsed header + hint. Expansion is applied here, to a
                // copy, so the stored transcript (and the persisted log) is never truncated.
                let expanded = if agent_version.is_some() {
                    transcript.as_ref().clone()
                } else {
                    self.expanded_transcript(transcript.as_slice())
                };
                let decorated: Vec<Line<'static>> = expanded
                    .iter()
                    .map(|line| decorate_row(line.clone(), inner.width, &theme))
                    .collect();
                let body = Paragraph::new(decorated).wrap(Wrap { trim: false });
                let lines = body.line_count(inner.width.max(1));
                let tail = lines.saturating_sub(inner.height as usize);
                // Same tail bookkeeping as the prompt screen, so the scroll keys work here too.
                *self.last_total_rows.lock().unwrap() = lines;
                *self.last_view_rows.lock().unwrap() = inner.height;
                let offset = match *self.scroll_offset.lock().unwrap() {
                    None => tail,
                    Some(o) => o.min(tail),
                }
                .min(u16::MAX as usize) as u16;
                f.render_widget(body.scroll((offset, 0)).block(block), f.area());
                if let Some(dialog) = &dialog {
                    render_dialog_overlay(f, dialog, selected);
                }
                if let Some(rewind) = &rewind {
                    render_rewind_overlay(f, rewind, rewind_selected);
                }
                if let Some(picker) = &model_picker {
                    render_model_overlay(f, picker, model_selected);
                }
                if let Some(picker) = &session_picker {
                    render_session_overlay(f, picker, session_selected);
                }
                // #847: the menu owns the WHOLE frame, so it goes last — after the pager body and
                // every picker it would otherwise be drawn under.
                if let Some(lines) = &menu_lines {
                    render_menu_overlay(f, lines, &theme);
                }
                // #387: this view has no activity pane, so the previous frame's agent-row click
                // targets are not on screen — a stale row must not steal the press.
                *self.agent_hit_rows.lock().unwrap() = Vec::new();
                return;
            }
            // #319: the expand pager for the last finished tool card. It owns the whole frame (like
            // the transcript pager) so the full output can be read without moving a single chat row;
            // the scroll keys are routed to it while it is open.
            // T-50, as for the transcript pager above: the close key is the live binding of
            // `toggle-card-pager`, so a rebind renames it and an unbind drops the hint.
            //
            // The card is cloned into a local FIRST so the guard is released before `keymap` is
            // taken: an `if let Some(card) = self.card_pager.lock()…` scrutinee would hold that
            // guard for the whole block and nest the two mutexes. It also means the keymap lock is
            // only taken when a pager is actually open, not on every frame.
            let card = self.card_pager.lock().unwrap().clone();
            if let Some(card) = card {
                let card_close = self
                    .keymap
                    .lock()
                    .unwrap()
                    .composer_binding(ComposerKey::ToggleCardPager)
                    .map_or_else(String::new, |key| {
                        format!(" \u{b7} {} to close", key.label())
                    });
                let block = Block::default()
                    .borders(Borders::ALL)
                    .title(format!("{} \u{b7} output{card_close}", card.title));
                let body = Paragraph::new(
                    card.lines
                        .iter()
                        .map(|l| {
                            Line::from(Span::styled(
                                l.clone(),
                                Style::default().fg(theme.resolve(Token::StatusText)),
                            ))
                        })
                        .collect::<Vec<_>>(),
                )
                .block(block);
                // The block's borders take two rows off the scrolled viewport: a 40-line body in
                // a 20-row frame scrolls 22 rows, not 20, so `End` still lands on the last line.
                let inner = f.area().height.saturating_sub(2) as usize;
                let max_scroll = card.lines.len().saturating_sub(inner) as u16;
                let off = (*self.card_pager_scroll.lock().unwrap()).min(max_scroll);
                f.render_widget(body.scroll((off, 0)), f.area());
                // #387: the pager replaces the whole frame, so the previous frame's agent-row
                // click targets are no longer on screen — a stale row must not steal the press.
                *self.agent_hit_rows.lock().unwrap() = Vec::new();
                return;
            }
            // #295 gap 4: the model's task list, behind `ctrl+t`. Same full-frame posture as the
            // card pager above: the list is a view of its own, so it must not be drawn over a chat
            // row that the operator is reading. Drawn only when it holds something — the toggle
            // refuses to open an empty panel, so this can never paint a bare box.
            //
            // The flag is read into a local FIRST: testing it inline would hold the `Mutex` guard
            // for the whole block, and the empty-list branch below writes that same flag — a
            // non-reentrant `Mutex` would deadlock the draw thread.
            let task_panel_open = *self.task_list_open.lock().unwrap();
            if task_panel_open {
                let tasks: Vec<TaskItem> = self.tasks.lock().unwrap().clone();
                if tasks.is_empty() {
                    // The list was emptied underneath an open panel (a `TodoWrite` with no
                    // items): close it rather than leave a view of nothing.
                    *self.task_list_open.lock().unwrap() = false;
                } else {
                    // T-50: the close key is read from the LIVE table, exactly as its sibling
                    // background panel below and the idle footer's `tasks` chip already do. A
                    // rebound `toggle-task-list` must be named under its new key, and an unbound
                    // one drops the hint instead of advertising a `ctrl+t` that does nothing.
                    let close = self
                        .keymap
                        .lock()
                        .unwrap()
                        .composer_binding(ComposerKey::ToggleTaskList)
                        .map_or_else(String::new, |key| {
                            format!(" \u{b7} {} to close", key.label())
                        });
                    let block = Block::default()
                        .borders(Borders::ALL)
                        .title(format!("task list \u{b7} {}{close}", tasks.len()));
                    let body = Paragraph::new(
                        tasks
                            .iter()
                            .map(|task| {
                                let (mark, token) = match task.status.as_str() {
                                    "completed" => ("\u{2714}", Token::Success),
                                    "in_progress" => ("\u{25fc}", Token::SpeakerJack),
                                    _ => ("\u{25fb}", Token::DimDetail),
                                };
                                Line::from(Span::styled(
                                    format!("{mark} {}", task.content),
                                    Style::default().fg(theme.resolve(token)),
                                ))
                            })
                            .collect::<Vec<_>>(),
                    )
                    .block(block);
                    f.render_widget(body, f.area());
                    // Like the pager: the frame now holds no agent rows, so a stale click target
                    // from the previous frame must not steal a press.
                    *self.agent_hit_rows.lock().unwrap() = Vec::new();
                    return;
                }
            }
            // #295 gap 2b: the live background-task list, behind `ctrl+b`. Same full-frame posture
            // as the task list above — the count on the status row told the operator how many
            // detached children were running and gave no way to see which ones, so this view
            // replaces the frame rather than overlaying a chat row the operator is reading.
            //
            // Read into locals FIRST (a guard held across the empty branch would deadlock on the
            // same non-reentrant `Mutex` when it writes the flag back).
            let background_panel_open = *self.background_list_open.lock().unwrap();
            if background_panel_open {
                // #617: children AND live monitors, in the one order the selection index
                // addresses — so the marked row is the row the stop key will act on.
                let rows = self.background_panel_rows();
                if rows.is_empty() {
                    // Everything finished underneath an open panel: close it rather than leave a
                    // view of nothing on screen.
                    *self.background_list_open.lock().unwrap() = false;
                } else {
                    let close = self
                        .keymap
                        .lock()
                        .unwrap()
                        .composer_binding(ComposerKey::ToggleBackgroundTasks)
                        .map_or_else(String::new, |key| {
                            format!(" \u{b7} {} to close", key.label())
                        });
                    // #617: the panel names its own two new chords in the same derived way (T-50) —
                    // the arrows that move the cursor and the key that stops the row it marks.
                    // Hard-coding either would let a rebind leave the panel advertising a dead
                    // chord, and the stop key especially has to be taught: the instrument it
                    // replaces was session-wide, so nothing on the pane introduced this one.
                    let (moves, stops) = {
                        let keymap = self.keymap.lock().unwrap();
                        let once = |action: ComposerKey| {
                            keymap
                                .composer_binding(action)
                                .map_or_else(String::new, |key| key.label())
                        };
                        let (up, down) = (
                            once(ComposerKey::PrevEntryOrScrollUp),
                            once(ComposerKey::NextEntryOrScrollDown),
                        );
                        let stop = once(ComposerKey::StopBackgroundRow);
                        let moves = if up.is_empty() || down.is_empty() {
                            String::new()
                        } else {
                            format!(" \u{b7} {up}/{down} to select")
                        };
                        let stops = if stop.is_empty() {
                            String::new()
                        } else {
                            format!(" \u{b7} {stop} to stop")
                        };
                        (moves, stops)
                    };
                    let selected = (*self.background_selected.lock().unwrap()).min(rows.len() - 1);
                    let block = Block::default().borders(Borders::ALL).title(format!(
                        "background tasks \u{b7} {}{moves}{stops}{close}",
                        rows.len()
                    ));
                    let body = Paragraph::new(
                        rows.iter()
                            .enumerate()
                            .map(|(at, row)| {
                                let (mark, token) = match row.status.as_str() {
                                    "stalled" => ("\u{26a0}", Token::Warning),
                                    "settled" => ("\u{25fc}", Token::SpeakerJackDim),
                                    _ => ("\u{25cf}", Token::SpeakerJack),
                                };
                                // The selection cursor is a separate column so the status mark
                                // keeps its meaning; the selected row's label is bolded, which is
                                // how this frame says "stop acts on THIS one".
                                let cursor = if at == selected { "\u{276f} " } else { "  " };
                                let label_style = if at == selected {
                                    Style::default()
                                        .fg(theme.resolve(Token::StatusText))
                                        .add_modifier(Modifier::BOLD)
                                } else {
                                    Style::default().fg(theme.resolve(Token::StatusText))
                                };
                                Line::from(vec![
                                    Span::styled(
                                        cursor,
                                        Style::default().fg(theme.resolve(Token::Hint)),
                                    ),
                                    Span::styled(
                                        format!("{mark} "),
                                        Style::default().fg(theme.resolve(token)),
                                    ),
                                    Span::styled(row.label.clone(), label_style),
                                    Span::styled(
                                        row_detail(row),
                                        Style::default().fg(theme.resolve(Token::DimDetail)),
                                    ),
                                ])
                            })
                            .collect::<Vec<_>>(),
                    )
                    .block(block);
                    f.render_widget(body, f.area());
                    // Like the pager and the task list: the frame holds no agent rows now, so a
                    // stale click target from the previous frame must not steal a press.
                    *self.agent_hit_rows.lock().unwrap() = Vec::new();
                    return;
                }
            }
            // Panes (#190): an information header, the transcript (fills), the composer between two
            // rules, and a status row. The header carries model/cwd/branch so the top row is not a
            // bare word.
            // #836: the composer soft-wraps, so its height is the WRAPPED row count (capped), not
            // one row per `\n`. The wrap must use the same inner width and lead the draw does,
            // or the box would reserve a different number of rows than it paints.
            //
            // #354: a `!` line shows the shell-form prompt `user〄host:~/cwd$ `, whose width is
            // variable, and the mode-switching `!` itself is hidden. Measure the lead first so
            // the wrap, caret park and click hit test all agree with what is painted.
            let shell_prompt = if shell_mode(&composer) {
                self.shell_prompt(&theme)
            } else {
                None
            };
            let lead_w = shell_prompt.as_ref().map_or_else(
                || {
                    let nick = self.nick.lock().unwrap();
                    composer_lead_width(&theme, &nick)
                },
                |(_, width)| *width,
            );
            let (shown_composer, bang_index) = match shell_composer_display(&composer) {
                Some((shown, bang)) => (shown, bang),
                None => (composer.clone(), usize::MAX),
            };
            let composer_w = f
                .area()
                .width
                .saturating_sub(lead_w)
                .max(1);
            // Read the caret once: the wrap carries it onto a row and the park puts the cursor on
            // the row it landed in, so the two cannot disagree about where it is.
            let caret_char = *self.composer_cursor.lock().unwrap() as usize;
            let shown_caret = if shell_prompt.is_some() && caret_char > bang_index {
                caret_char - 1
            } else {
                caret_char
            };
            let c_rows = composer_rows(&shown_composer, composer_w, shown_caret);
            let composer_line_count = (c_rows.len() as u16).clamp(1, COMPOSER_MAX_ROWS);
            // #319: running tool cards and the sub-agent tree are pinned directly above the input,
            // as their own pane. The transcript keeps `Min(1)`; when nothing is running the pane is
            // zero rows and the conversation gets them back.
            let (activity, agent_hits) = self.activity_lines(f.area().width);
            let activity_h = activity.len() as u16;
            // #319: the startup splash stands above the header. It is skipped on a frame too short
            // or too narrow to hold it without squeezing the transcript.
            //
            // #809: two independent gates, both needed. `ui.splash` (default `Full`) decides whether
            // the ART may draw at all, and `splash_collapsed` says the session already has text — a
            // resumed session BEFORE its replay, or any session at its first message. Once text is
            // up the art costs a conversation 28 rows to repeat a mark the operator has seen, which
            // is the defect; the one-row compact mark is all that is allowed to remain.
            let mode = *self.splash_mode.lock().unwrap();
            let stage = *self.splash_stage.lock().unwrap();
            let full_art_allowed =
                mode == crate::splash::SplashMode::Full && stage == crate::splash::SplashStage::Art;
            let banner = if mode == crate::splash::SplashMode::Off {
                Vec::new()
            } else if full_art_allowed {
                let rendition = *self.rendition.lock().unwrap();
                // #798: the judge's startup verdict, when the launch pass measured one. Read before
                // the theme split so BOTH renditions carry it — the default splash has no facts row
                // of its own, so borrowing the `irc` branch's would leave the warning invisible on
                // the theme most sessions run.
                let health = self.memory_health.lock().unwrap().clone();
                if theme.is_irc() {
                    // #760: the `irc` splash names the build, the model, the session and the cwd, so
                    // it needs the facts the default mark does not. Read them under their locks only
                    // for the length of this call, never across the draw.
                    let (model, session) = {
                        let display = self.session_display.lock().unwrap().clone();
                        let label = self.session_label.lock().unwrap().clone();
                        let model = self.model.lock().unwrap().clone();
                        (model, if display.is_empty() { label } else { display })
                    };
                    let cwd = self.cwd.lock().unwrap().display().to_string();
                    // #809: the load animation, only while the artifact may still change. A
                    // static wordmark passes `None`, so a settled mark costs no overlay work.
                    let anim = if self.splash_animating.load(Ordering::Relaxed) {
                        Some(crate::splash::overlay(
                            self.splash_frame.load(Ordering::Relaxed),
                        ))
                    } else {
                        None
                    };
                    irc_banner_lines(
                        f.area().width,
                        f.area().height,
                        &theme,
                        rendition,
                        crate::build_stamp::version(),
                        &model,
                        &session,
                        &cwd,
                        health.as_deref(),
                        anim.as_ref(),
                    )
                } else {
                    banner_lines(
                        f.area().width,
                        f.area().height,
                        &theme,
                        rendition,
                        health.as_deref(),
                    )
                }
            } else if mode == crate::splash::SplashMode::Compact
                || stage == crate::splash::SplashStage::Compact
            {
                // An operator who asked for `compact` gets the one-row mark for the whole session:
                // the art never draws, and the mark keeps drawing once the session has text —
                // asking for it means exactly that. A RESUMED session reaches here too while its
                // replay runs: it was given the mark at launch and keeps it until its own turn.
                let health = self.memory_health.lock().unwrap().clone();
                compact_banner(f.area().width, f.area().height, &theme, health.as_deref())
            } else {
                // #809/`Full`: the session has text, so the art GIVES WAY ENTIRELY rather than
                // shrinking to a one-row mark. The mark costs a row wherever it is drawn, and every
                // row it took was one the transcript or the header wanted: with it a tail view's
                // header was pushed off row 0 (`gate149` reads row 0), a question dialog's
                // explanation lost its last row (`gate154`), a selection could not settle in its
                // pane (`gate66`, `gate72`, `gate73`), and the trust dialog never painted
                // (`gate53`). What the art no longer says, the header says instead.
                Vec::new()
            };
            // #771: the bottom bar is one row, or two when `ui.status_lines=2`. The extra row is
            // taken from the transcript's `Min(1)` above it, so a two-line session shortens the
            // conversation by exactly the line it draws — never more.
            let status_h = self.status_lines();
            // #792: the `AskUserQuestion` dialog is no longer painted OVER the transcript — it takes
            // its own region below the status bar, so the assistant text that explains what is
            // being decided stays readable above it. Its rows come out of the transcript's `Min(1)`
            // exactly as the #771 second status row does: the conversation shortens by precisely
            // the lines the dialog draws, and no transcript row is ever hidden behind it.
            //
            // The block is the dialog's bordered height plus one separating rule, and it is clamped
            // to leave the transcript at least one row on a frame too short for both.
            let question_block = question.as_ref().map_or(0, |dialog| {
                let need = question_region_height(dialog, f.area().width);
                (need + 1).min(f.area().height.saturating_sub(1))
            });
            let chunks = Layout::vertical([
                Constraint::Length(banner.len() as u16), // #319 ASCII mark
                Constraint::Length(1),                   // header (#190)
                Constraint::Min(1),                      // transcript
                Constraint::Length(activity_h),          // live tool cards + agent tree (#319)
                Constraint::Length(1),                   // rule above the composer (#200)
                Constraint::Length(composer_line_count), // composer (T-11: grows with the buffer)
                Constraint::Length(1),                   // rule below the composer (#200)
                Constraint::Length(status_h as u16),     // status (one row, or two — #771)
                Constraint::Length(question_block),      // question dialog, below the bar (#792)
            ])
            .split(f.area());
            // The bar's own rows: `[0]` is always the identity line; `[1]` exists only when two
            // lines were asked for. Splitting the block here (rather than a second layout
            // constraint) keeps every `chunks[7]` below meaning "the whole bar" for the width that
            // the line-1 reservation measures against.
            let bar_rows = Layout::vertical([
                Constraint::Length(1), // identity + activity (always)
                Constraint::Length(status_h.saturating_sub(1) as u16), // context line (#771)
            ])
            .split(chunks[7]);
            if activity_h > 0 {
                // #387: the pane's origin turns each recorded row index into the terminal row a
                // click resolves; `activity_lines` produced both the rows and their indices.
                *self.agent_hit_rows.lock().unwrap() = agent_hits
                    .into_iter()
                    .map(|(index, id)| (chunks[3].y + index as u16, id))
                    .collect();
                f.render_widget(Paragraph::new(activity), chunks[3]);
            } else {
                *self.agent_hit_rows.lock().unwrap() = Vec::new();
            }
            // #809: whether a banner was drawn at all. The header reads this to know whether the
            // `irc` `-!- session` row is on screen, and it has to be taken BEFORE the banner is
            // moved into the renderer below.
            let banner_blank = banner.is_empty();
            // #809: the `irc` banner's own `-!- session` row is drawn by the FULL art only -- the
            // one-row compact mark carries no facts, so a collapsed frame is blank of the name even
            // though a mark is on screen. The header's suppression keys on THIS, not on
            // `banner_blank`, or a resumed `irc` session (compact mark during the replay, #147) would
            // have the name on neither surface.
            let irc_session_row_drawn = theme.is_irc() && full_art_allowed;
            if !banner_blank {
                f.render_widget(Paragraph::new(banner), chunks[0]);
            }
            // The header (#190), dimmed chrome. Empty → a blank row (harmless). #387: an agent
            // view replaces the session header with the agent's own (which agent, of how many,
            // its brief/state, and the keys to move on), so the operator always knows the pane.
            let header = match &view {
                View::Agent(id) => self.agent_header(id),
                View::Tail(_) => self.tail_header(),
                View::Main => self.header.lock().unwrap().clone(),
            };
            // #295 gap 5: name the history the model is no longer shown. The transcript pane keeps
            // every row (it is the whole conversation), so without this line a folded session
            // paints exactly like a short one and the operator cannot tell that the oldest turns
            // stopped riding the request. `0` appends nothing, leaving an ordinary header
            // byte-identical.
            //
            // Main view only: the figure describes the **lead's** request, and a sub-agent folds
            // under its own key (#346). An agent view already draws its own header, so appending
            // the lead's count there would attribute one thread's fold to another.
            let folded = match &view {
                View::Main => *self.folded_history.lock().unwrap(),
                View::Agent(_) | View::Tail(_) => 0,
            };
            // #737: which session this window is. The operator could not tell one conversation
            // from another -- worst right after `/resume` -- because the header named the model,
            // the cwd and the branch but never the session itself.
            //
            // Placed directly after the leading `jack` segment, NOT appended: the row clips at the
            // right edge, and appending to a long cwd was measured dropping the id's last digit
            // (`0b66ef3` for `0b66ef30`) -- so the one field the issue says must ALWAYS be visible
            // would be the first to disappear. The `irc` theme draws this in its own status bar
            // instead (below), so adding it here too would print it twice; every other theme has
            // no such field, and this row is the one that is always drawn. The label is empty
            // until the runner resolves it, so a renderer with no session (the scripted test seam)
            // paints exactly as it did before.
            //
            // Main view only, for the same reason `folded` above is: an agent view draws the
            // AGENT's header, and splicing the session's name into it is both wrong (that row
            // describes which child is running, not which conversation is open) and costly — the
            // insert is ` \u{b7} <name> \u{b7} <short id> \u{b7} `, ~40 columns, which pushed the
            // agent row's own tail past the right-edge clip: `\u{b7} running` painted as
            // `\u{b7} runnin`, and the #387 gates that assert a live child says `running` went red.
            // The agent header is bounded by its own content; the session field belongs to the
            // session header alone.
            //
            // #809: the `irc` theme normally shows this in its own `-!- session` banner row, which
            // is why it is suppressed here. But that row belongs to the FULL art, and #809 takes the
            // art away as soon as the screen has text (and on a resumed session replaces it with the
            // one-row mark), so the row is gone on exactly the frames that matter — and the
            // suppression would leave the irc session with no name anywhere. The rule is therefore
            // "the row is missing, so the header says it", not "the theme is irc, so stay quiet": an
            // irc session with the art up still keeps its banner row and no duplicate.
            let session_field = match &view {
                View::Main if !irc_session_row_drawn => {
                    let display = self.session_display.lock().unwrap().clone();
                    if display.is_empty() {
                        self.session_label.lock().unwrap().clone()
                    } else {
                        display
                    }
                }
                _ => String::new(),
            };
            let hint = Style::default().fg(theme.resolve(Token::Hint));
            let mut header_spans = if session_field.is_empty() {
                vec![Span::styled(header, hint)]
            } else {
                // `jack · <session> · model · cwd · branch`
                match header.split_once(" \u{b7} ") {
                    Some((lead, rest)) => vec![
                        Span::styled(lead.to_string(), hint),
                        Span::styled(format!(" \u{b7} {session_field} \u{b7} {rest}"), hint),
                    ],
                    None => vec![Span::styled(
                        format!("{header} \u{b7} {session_field}"),
                        hint,
                    )],
                }
            };
            if folded > 0 {
                header_spans.push(Span::styled(
                    folded_history_label(folded),
                    Style::default().fg(theme.resolve(Token::Hint)),
                ));
            }
            f.render_widget(Paragraph::new(Line::from(header_spans)), chunks[1]);
            // The transcript is **frameless** (#173 "never a box", extended by #295/U5). #173 banned
            // the four-sided `Block::bordered()` that flanked every row with `│` cells — a
            // terminal-native drag to select a line copied the frame, and the side columns cost two
            // cells of text per row. It kept a top rule as a substitute; that half is gone, and the
            // reason is measured, not stylistic: the composer directly below already draws a rule
            // above and below itself (#200), so `Borders::TOP` here produced two stacked rules where
            // one belongs. Dropping only the border TITLE (#295/U5's first commit) made
            // that duplicate visible — `jack────…` had been the top rule all along. What remains is
            // the rule inventory `conformance/fixtures/tui/parity/paint.txt` records: none above the
            // transcript, one above and one below the input. #173's substantive half — selectable
            // content is never boxed — is untouched; there is no box and now no frame row either.
            // Bordered boxes stay on DIALOGS (`render_dialog_overlay`), which are not drag-selected.
            let inner = chunks[2];
            // #584: record the pane's inner width as this frame draws into it, so the next answer
            // is folded at a budget that fits inside the pane rather than at the bare `ROW_WRAP`.
            // Recorded BEFORE `heights` below, which is where the pane's geometry is first used.
            self.note_answer_width(inner.width);
            // Auto-scroll to the newest content (#186), measured through the **cached** per-line
            // wrapped heights (T-20/T-22) rather than by re-wrapping the whole history every frame.
            // The view is held as an **absolute** top-row offset (#343): `None` follows the tail, and
            // a scroll pins a fixed row. Absolute is the point — new output extends the content
            // below a pinned offset and cannot pull the frame the operator is reading or selecting.
            // Only the logical lines the viewport actually shows are handed to the paragraph, and the
            // measured prefix before them becomes the paragraph's own scroll offset, so the frame is
            // byte-for-byte the same as wrapping everything — for a slice whose size is the pane,
            // not the conversation.
            // #387: an agent transcript has its own height table (main's cache is keyed to main's
            // content version), measured here; main keeps the cached path unchanged.
            let heights: Vec<u16> = if agent_version.is_some() {
                transcript
                    .iter()
                    .map(|line| wrapped_height(line, inner.width))
                    .collect()
            } else {
                self.heights(inner.width)
            };
            let total: usize = heights.iter().map(|h| *h as usize).sum();
            let view = inner.height as usize;
            let tail = total.saturating_sub(view);
            let pinned_offset = {
                let mut off = self.scroll_offset.lock().unwrap();
                let selecting = self.selection.lock().unwrap().is_some();
                match *off {
                    None => tail,
                    Some(o) => {
                        let o = o.min(tail);
                        // At the bottom is live again — unless a selection pins it there.
                        if o >= tail && !selecting {
                            *off = None;
                        }
                        o
                    }
                }
            };
            // Output that arrived while the view is pinned raises the pill; the frame itself does
            // not move, because the offset above is absolute.
            {
                let version =
                    agent_version.unwrap_or_else(|| *self.transcript_version.lock().unwrap());
                let mut seen = self.seen_version.lock().unwrap();
                if version != *seen {
                    let pinned = self.scroll_offset.lock().unwrap().is_some();
                    if pinned {
                        *self.unseen.lock().unwrap() = true;
                    }
                    *seen = version;
                }
            }
            *self.last_total_rows.lock().unwrap() = total;
            *self.last_view_rows.lock().unwrap() = inner.height;
            let back = tail.saturating_sub(pinned_offset).min(u16::MAX as usize) as u16;
            let (start, end, inner_scroll) = viewport_window(&heights, inner.height, back);
            let end = end.min(transcript.len());
            let start = start.min(end);
            // #358: the keyboard focus marker sits on a collapsible block's first row. The glyph it
            // swaps in is the same width as the bullet it replaces, so the row's wrapped height —
            // measured above — does not change when focus moves.
            // #387: block focus/expansion indices address MAIN's runs and thinking blocks, so they
            // are meaningless on an agent transcript — never mark a row there.
            let focus_start = if agent_version.is_some() {
                None
            } else {
                self.focus
                    .lock()
                    .unwrap()
                    .and_then(|focused| self.block_start(focused))
            };
            let window: Vec<Line<'static>> = transcript[start..end]
                .iter()
                .enumerate()
                .map(|(offset, line)| {
                    let row = decorate_row(line.clone(), inner.width, &theme);
                    if focus_start == Some(start + offset) {
                        mark_focus_row(row)
                    } else {
                        row
                    }
                })
                .collect();
            // #472: bottom-anchor the transcript against the pinned activity pane.
            //
            // The pane is `Min(1)`, so a conversation shorter than the space it is given is drawn
            // from the TOP of its chunk and leaves every unused row as a blank band directly above
            // the child panel — the issue's "~13 empty rows between the transcript and the panel",
            // which is what made the screen read as mostly empty space with a jittering block at
            // the bottom. The window is already the TAIL of the conversation whenever the view
            // follows the live end, so the rows it produces are the ones that should touch the
            // panel; padding them down from the top is the same window at the wrong origin. Only a
            // window that ENDS at the last line is shifted, so a pinned scrollback reads from the
            // top of the viewport exactly as before.
            //
            // The first windowed line may be partly scrolled past (`inner_scroll` rows of it are
            // above the viewport), so those rows are NOT part of what is drawn and must not count
            // as used space — without the subtraction a scrolled window under-reports its gap by
            // the scrolled rows and leaves a small band.
            let pad_below = if end == transcript.len() {
                let used: usize = heights[start..end].iter().map(|h| *h as usize).sum();
                let drawn = used.saturating_sub(inner_scroll as usize);
                inner
                    .height
                    .saturating_sub(drawn.min(u16::MAX as usize) as u16)
            } else {
                0
            };
            let pane_area = Rect {
                y: chunks[2].y + pad_below,
                height: chunks[2].height.saturating_sub(pad_below),
                ..chunks[2]
            };
            paint_transcript_pane(f.buffer_mut(), pane_area, window, inner_scroll);
            // #343: record exactly what the pane shows (the cells and the soft-wrap boundaries) so a
            // mouse selection can be turned back into the text the user saw, then tint it. Done
            // before the pill/chrome overlays, so those never leak into a copy.
            // #472: the rows are read back out of the buffer, so the table must start at the row
            // the pane was actually painted at — the shifted `pane_area`, not `inner` — and cover
            // the rows it actually has. A click resolves through this table, so an origin that
            // disagreed with the paint would copy text from one row above the cell the operator
            // dragged over.
            {
                let sel = *self.selection.lock().unwrap();
                let buf = f.buffer_mut();
                let pane_rows = pane_area.height as usize;
                let mut rows: Vec<SelectionRow> = Vec::with_capacity(pane_rows);
                let mut cursor = start;
                let mut skip = inner_scroll as usize;
                while rows.len() < pane_rows && cursor < end {
                    let h = heights.get(cursor).copied().unwrap_or(1) as usize;
                    let visible = h.saturating_sub(skip);
                    for k in 0..visible {
                        if rows.len() >= pane_rows {
                            break;
                        }
                        let y = pane_area.y + rows.len() as u16;
                        let mut cells = Vec::with_capacity(inner.width as usize);
                        for x in inner.x..inner.x + inner.width {
                            match buf[(x, y)].symbol().chars().next() {
                                Some(ch) => cells.push(ch),
                                None => cells.push(CELL_CONTINUATION),
                            }
                        }
                        rows.push(SelectionRow {
                            line: cursor,
                            wrap: (k + skip) as u16,
                            cells,
                            continuation: k + skip > 0,
                            fold: fold_rows.get(cursor).copied().unwrap_or_default(),
                        });
                    }
                    skip = 0;
                    cursor += 1;
                }
                if let Some(sel) = sel.filter(|_| !rows.is_empty()) {
                    let (a, b) = ordered_selection(sel);
                    for (r, row) in rows.iter().enumerate() {
                        if (row.line, row.wrap) < (a.line, a.wrap)
                            || (row.line, row.wrap) > (b.line, b.wrap)
                        {
                            continue;
                        }
                        let from = if (row.line, row.wrap) == (a.line, a.wrap) {
                            a.col
                        } else {
                            0
                        };
                        let to = if (row.line, row.wrap) == (b.line, b.wrap) {
                            b.col.saturating_add(1).min(inner.width)
                        } else {
                            inner.width
                        };
                        for c in from..to {
                            if let Some(cell) = buf.cell_mut((inner.x + c, pane_area.y + r as u16))
                            {
                                cell.set_style(Style::default().add_modifier(Modifier::REVERSED));
                            }
                        }
                    }
                }
                *self.selection_view.lock().unwrap() = Some(SelectionView {
                    area: pane_area,
                    rows,
                });
            }
            // #343: the jump-to-live pill, centred on the pane's last row — directly above the
            // composer rule. Present only while the view is pinned AND output has arrived since.
            if let Some(pill) = self.pill_rect() {
                f.render_widget(Clear, pill);
                f.render_widget(
                    Paragraph::new(Line::from(Span::styled(
                        PILL_LABEL,
                        Style::default()
                            .fg(theme.resolve(Token::Hint))
                            .add_modifier(Modifier::BOLD),
                    ))),
                    pill,
                );
            }
            // The composer prompt on its OWN row, followed by the live composer text (#132): the
            // user must see what they type. ratatui's draw is a *diff* against the previous buffer
            // and skips blank cells, so a plain ASCII space after `❯` is never emitted (the row
            // glued to the status as "❯?…"). Styling the prompt span gives that space cell a
            // non-default style, so the diff writes it and the wire carries a real `"❯ "` (chevron
            // + U+0020) — the M5 liveness needle. The composer text is a second span so it redraws
            // as it grows/shrinks (and vacated cells are cleared by the diff).
            // The composer is bounded ABOVE and BELOW by a horizontal rule (#200; the oracle
            // `conformance/fixtures/tui/pty/main-ui.txt`): a visibly bounded input with no side
            // borders, so a drag never grabs a frame glyph and the input no longer looks adrift.
            let rule = "\u{2500}".repeat(f.area().width as usize);
            f.render_widget(Paragraph::new(rule.clone()), chunks[4]);
            // The composer prompt (#132, T-10/T-11): the chevron on the FIRST display row, a
            // two-cell continuation indent on the rest so a wrapped or multiline buffer aligns
            // under the text. #836: one `Line` per WRAPPED row, so text past the right edge wraps
            // instead of vanishing off the side of the box.
            // T-42 (§9.2): a leading `!` puts the composer in **shell mode**, and the prompt
            // signals it by changing colour. The chevron GLYPH stays `❯` — the M5 liveness needle
            // and the #132 prompt assertions read it — so the mode is carried by colour alone;
            // there are no side borders to recolour (#173: selectable content is never boxed).
            //
            // #513: before the key reader is live the prompt is muted to the hint colour. The
            // glyph stays `❯` (the M5 liveness needle and the #132 prompt assertions read it);
            // only the colour says "not yet live", joined by the `starting…` status hint below.
            // #354: the normal `❯ ` prompt stays in `Success` (muted to `Hint` before the key
            // reader is live); shell mode paints its own coloured `user〄host:~/cwd$ ` lead below.
            let prompt_color = if input_live {
                theme.resolve(Token::Success)
            } else {
                theme.resolve(Token::Hint)
            };
            // #836: the caret row is kept inside the box. A draft taller than the cap scrolls the
            // VIEW to the caret rather than growing the frame; offset 0 while it fits, so a short
            // draft is untouched and no pinned frame moves.
            let caret_row = c_rows
                .iter()
                .position(|r| r.caret_at.is_some())
                .unwrap_or(0);
            let view_h = composer_line_count as usize;
            let view_top = caret_row.saturating_sub(view_h.saturating_sub(1));
            let mut c_spans: Vec<Line> = Vec::with_capacity(view_h);
            for (drawn, (_, r)) in c_rows
                .iter()
                .enumerate()
                .skip(view_top)
                .take(view_h)
                .enumerate()
            {
                // #738: the `irc` theme draws the short bracketed label instead of the chevron;
                // every other theme keeps `❯ ` byte-for-byte, so the pinned frames are untouched.
                // #836: the chevron goes on the FIRST DRAWN row, not on global row 0 — once a
                // tall draft scrolls, row 0 is off screen and the in-box chevron (the M5 liveness
                // needle) would leave the box with the top row it is expected to mark.
                let lead: Vec<Span<'static>> = if let Some((spans, _)) = &shell_prompt {
                    if drawn == 0 {
                        spans.clone()
                    } else {
                        vec![Span::raw(" ".repeat(lead_w as usize))]
                    }
                } else if drawn == 0 {
                    if theme.is_irc() {
                        vec![Span::styled(
                            crate::irc::prompt_label(&self.nick.lock().unwrap()),
                            Style::default().fg(prompt_color),
                        )]
                    } else {
                        vec![Span::styled("\u{276f} ", Style::default().fg(prompt_color))]
                    }
                } else if theme.is_irc() {
                    vec![Span::raw(crate::irc::prompt_cont(&self.nick.lock().unwrap()))]
                } else {
                    vec![Span::raw("  ")]
                };
                let mut row_spans = lead;
                row_spans.push(Span::raw(r.text.clone()));
                c_spans.push(Line::from(row_spans));
            }
            f.render_widget(Paragraph::new(c_spans), chunks[5]);
            // T-40: the permission-mode indicator, right-aligned on the composer's FIRST row — the
            // "composer's indicator" the row names. Drawn only when the first composer line leaves
            // it room, so it can never clobber the text the user is typing. The label names the
            // mode actually in force (shift+tab is wired to the engine), never a decorative string.
            let mode = self.perm_mode.lock().unwrap().clone();
            let badge = format!(" {mode} ");
            // #836: the row the badge would sit beside is the first DISPLAY row, not the first
            // physical line — a wrapped draft's first row is at most `composer_w` cells, so
            // measuring the unwrapped line would over-reserve and hide the badge needlessly.
            let first_line = c_rows.first().map_or(0, |r| r.text.chars().count()) as u16;
            let badge_w = badge.chars().count() as u16;
            // #295 U4: the mode must never be unobservable. When the first composer line is long
            // there is no room beside it, and the badge used to be skipped entirely — so the mode
            // disappeared exactly while the operator was typing, the one moment it matters. The
            // footer carries it instead (U4: "footer shows mode in words"), so exactly one of the
            // two rows always names the mode; the flag below keeps it from being drawn twice.
            // #738: the `4` here was the two-cell `❯ ` lead plus a two-cell gap; the lead is
            // now measured (`lead_w`) so the badge claims exactly the space the text does.
            let badge_here = chunks[5].width > badge_w + first_line + lead_w + 2;
            if badge_here {
                let badge_area = Rect {
                    x: chunks[5].x + chunks[5].width - badge_w,
                    y: chunks[5].y,
                    width: badge_w,
                    height: 1,
                };
                f.render_widget(
                    Paragraph::new(Span::styled(
                        badge,
                        Style::default().fg(theme.resolve(Token::StatusText)),
                    )),
                    badge_area,
                );
            }
            f.render_widget(Paragraph::new(rule), chunks[6]);
            // #213 (T-53): the completion dropdown, drawn as a small overlay at the bottom of the
            // transcript pane — directly above the composer. A list, not a box: no side borders.
            let matches = self.slash_matches.lock().unwrap().clone();
            if !matches.is_empty() {
                let sel = (*self.slash_sel.lock().unwrap()).min(matches.len() - 1);
                // #253: the row band the dropdown may use, one row short of the pane so it never
                // covers the composer. The highlighted row EXPANDS into its full details, so the
                // window has to be measured in real rows, not one per match.
                let band = chunks[2].height.saturating_sub(1).max(1) as usize;
                let width = chunks[2].width as usize;
                let desc_col = width.saturating_sub(4);
                // #350: a loaded (`--plugin-dir`) command's own description and usage, from the
                // frontmatter parse the runner did — so the menu annotates it instead of falling
                // back to a generic placeholder.
                let loaded: Vec<(String, String, Option<String>)> = self
                    .slash_plugin_commands
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|c| (c.name.clone(), c.description.clone(), c.usage.clone()))
                    .collect();
                let loaded_row = |m: &str| -> Option<(String, Option<String>)> {
                    loaded
                        .iter()
                        .find(|(name, _, _)| name == m)
                        .map(|(_, desc, usage)| (desc.clone(), usage.clone()))
                };
                // One row's annotation and usage (#350): the built-in registry first, then a
                // loaded command's own description/hint. `None` only for a name neither knows
                // (e.g. a `@path` completion row).
                let describe = |m: &str| -> Option<(String, Option<String>)> {
                    if let Some(c) = crate::slash_menu::entry(m) {
                        let about = if c.alias_of.is_some() {
                            format!("\u{2192} {}", c.description)
                        } else {
                            c.description.to_string()
                        };
                        return Some((about, c.usage.map(str::to_string)));
                    }
                    loaded_row(m)
                };
                // Built first: the expansion's height is an input to the window, so the text must
                // exist before the slice is chosen.
                let detail = |m: &str| -> Vec<String> {
                    let mut out = Vec::new();
                    let (full, usage) = match describe(m) {
                        Some((about, usage)) => (about, usage),
                        None => (String::new(), None),
                    };
                    if let Some(usage) = usage {
                        out.push(format!("    {usage}"));
                    }
                    for chunk in wrap_words(&full, width.saturating_sub(4)) {
                        out.push(format!("    {chunk}"));
                    }
                    out
                };
                let mut sel_rows = 1;
                if let Some(m) = matches.get(sel) {
                    // Capped to a third of the band, so on a tiny terminal the expansion never
                    // eats the list — the caller clips the remainder with `…` below.
                    sel_rows += detail(m).len().min((band / 3).max(1));
                }
                let mut off = self.slash_off.lock().unwrap();
                let (start, end, above, below, fitted) =
                    crate::viewport::window_expanded(matches.len(), sel, band, *off, sel_rows);
                *off = start;
                // PgUp/PgDn move by this, so it is measured from what was really painted rather
                // than guessed at (#253).
                *self.slash_menu_page.lock().unwrap() = band;
                let rows = end - start;
                // The area is measured in VISUAL LINES, not in matches: the selected row also
                // emits its `fitted` expansion lines, and a rect sized to the match count clipped
                // them off the bottom — the usage line the expansion exists to show.
                let lines_used = rows
                    + if sel >= start && sel < end { fitted } else { 0 }
                    + usize::from(above)
                    + usize::from(below);
                let area = Rect {
                    x: chunks[2].x,
                    y: chunks[2].y + chunks[2].height.saturating_sub(lines_used as u16),
                    width: chunks[2].width,
                    height: lines_used as u16,
                };
                let mut lines: Vec<Line> = Vec::new();
                if above {
                    lines.push(Line::from(Span::styled(
                        format!("  \u{2191} {} more", start),
                        Style::default().fg(theme.resolve(Token::StatusText)),
                    )));
                }
                for (i, m) in matches.iter().enumerate().take(end).skip(start) {
                    let is_sel = i == sel;
                    let style = if is_sel {
                        Style::default()
                            .fg(theme.resolve(Token::SpeakerJack))
                            .add_modifier(Modifier::BOLD)
                    } else {
                        Style::default().fg(theme.resolve(Token::SpeakerUser))
                    };
                    // The name, then its description dimmed beside it — truncated to the column
                    // so a long description cannot push the row off the edge (#253). A loaded
                    // (`--plugin-dir`) command shows its own description (#350), never a
                    // placeholder; only a non-command completion row has nothing to say.
                    let about = describe(m).map(|(about, _)| about).unwrap_or_default();
                    let name_w = m.chars().count() + 2;
                    let room = desc_col.saturating_sub(name_w);
                    let mut spans = vec![Span::styled(format!("  {m}"), style)];
                    if room > 1 {
                        let shown = clip(&about, room);
                        spans.push(Span::styled(
                            format!("  {shown}"),
                            Style::default().fg(theme.resolve(Token::StatusText)),
                        ));
                    }
                    lines.push(Line::from(spans));
                    // The highlighted row expands in place; the rows under it shift down.
                    if is_sel && fitted > 0 {
                        for line in detail(m).into_iter().take(fitted) {
                            lines.push(Line::from(Span::styled(
                                line,
                                Style::default().fg(theme.resolve(Token::StatusText)),
                            )));
                        }
                    }
                }
                if below {
                    lines.push(Line::from(Span::styled(
                        format!("  \u{2193} {} more", matches.len() - end),
                        Style::default().fg(theme.resolve(Token::StatusText)),
                    )));
                }
                f.render_widget(Clear, area);
                f.render_widget(Paragraph::new(lines), area);
            }
            // Park the real terminal cursor at the end of the composer (#145). ratatui emits
            // `ESC[?25h` + a CUP for any frame that sets a cursor position, and `ESC[?25l`
            // otherwise — before this nothing ever set one, so the cursor was hidden 27× and
            // shown 0×: no blinking caret, nothing showing where typing goes.
            // The caret sits at `composer_cursor` (a click moves it, #200). T-11: map the char
            // index to its (line, column) so a multiline composer parks the cursor on the right
            // row. #738: it steps over `lead_w`, so under `irc` the caret lands after the whole
            // `[<nick>] > ` label rather than two cells into it.
            // #836: the caret's row and column come from the WRAPPED layout, and the row is the
            // one actually on screen — a draft taller than the cap keeps the caret in the view,
            // so the cursor is never parked on a row scrolled out of the box.
            let caret_col = c_rows.get(caret_row).and_then(|r| r.caret_at).unwrap_or(0);
            let cursor_x = (chunks[5].x + lead_w + caret_col)
                .min(chunks[5].x + chunks[5].width.saturating_sub(1));
            let cursor_y = (chunks[5].y + caret_row.saturating_sub(view_top) as u16)
                .min(chunks[5].y + chunks[5].height.saturating_sub(1));
            f.set_cursor_position((cursor_x, cursor_y));
            // Status row (#12, T-09/T-32/T-33). Three states, in precedence order:
            //   1. a set `status` — the app's stop label after a turn, or an error — wins;
            //   2. a turn is in flight → the live spinner row — the verb always, red once it has
            //      been silent for ~3 s; the elapsed clock and `↑ N / ↓ N tokens` only after 30 s; the
            //      interrupt key on this line — #295-U2/U4. The verb is fixed for the life of the
            //      turn;
            //   3. otherwise idle → the KEY HINTS from the keymap table (`composer_hints`), or a
            //      blank row when the keymap exposes none — never a hint that advertises a dead key
            //      (#145/T-50). `? for shortcuts` and `/effort` were drawn here but neither worked,
            //      so they were dropped (#145).
            // Every span is drawn in the colour its `Token` resolves to through the ACTIVE theme
            // (T-02): the row names no literal colour, only meanings.
            //
            // #343: `copied N chars` is a brief acknowledgement of the selection copy. It sits
            // below a real status/error but above the idle hints, and is dropped once stale so it
            // does not become permanent chrome.
            let copy_hint = {
                let mut hint = self.copy_hint.lock().unwrap();
                let fresh = hint
                    .as_ref()
                    .filter(|pair| pair.1.elapsed() < Duration::from_secs(2))
                    .map(|pair| pair.0.clone());
                if fresh.is_none() {
                    *hint = None;
                }
                fresh
            };
            // #685: a notice that landed MID-TURN rides the live row, dimmed and ahead of the
            // spinner, so a background report is visible while the turn still runs instead of
            // only after it ends.
            //
            // #799: NOT gated on the working row any more. A held peer message is by definition
            // an IDLE frame — the turn it is waiting for has not started — so the old gate kept
            // the `✉ 1 peer msg` marker off exactly the screen it exists for. A `None` notice
            // still adds no span, so every frame that never sets one is byte-identical.
            let live = self.live_notice.lock().unwrap().clone();
            // #771: the whole line build lives in `identity_spans` — same precedence, same
            // measure-the-row-you-draw rule (the suffix it reserves for IS the suffix it returns),
            // so the two-line path cannot drift from the one-line one. The mid-turn notice is passed
            // IN so the single `…` budget covers it too.
            let spans = self.identity_spans(
                &theme,
                &status,
                working,
                copy_hint,
                input_live,
                live,
                &mode,
                badge_here,
                bar_rows[0].width,
                waiting_for_you,
            );
            // #913: publish the chip's cell as a terminal `Rect` for the mouse handler, BEFORE
            // `spans` is moved into the paragraph. Read back off the very spans that are about to
            // be painted rather than recomputed from the inputs, so the click target cannot drift
            // from the row — a chip the `…` fit shed leaves `None` and swallows nothing.
            *self.background_chip_rect.lock().unwrap() = {
                // The chip is drawn as `[` + text + `]` — three spans, the brackets coming from
                // `field_group` — so the cell is found on the text span and backed up over its
                // opening bracket. Keyed on the `run: ` prefix, which #772 fixes and no other field
                // on this bar uses. #133 makes it a `contains`, not a `starts_with`: while the
                // background dots animate they are drawn INSIDE this cell, ahead of `run: `, and the
                // operator should be able to click the whole chip — dots included — exactly as
                // before.
                let mut col = 0u16;
                let mut hit = None;
                for span in &spans {
                    let text = span.content.as_ref();
                    let width = text.chars().count() as u16;
                    if text.contains("run: ") {
                        // `col` sits on the text because the `[` was its own span; back up one for
                        // it and count both brackets into the width.
                        hit = Some((col.saturating_sub(1), width + 2));
                        break;
                    }
                    col = col.saturating_add(width);
                }
                hit.filter(|_| bar_rows[0].width > 0)
                    .map(|(col, width)| Rect {
                        x: bar_rows[0].x + col,
                        y: bar_rows[0].y,
                        width,
                        height: 1,
                    })
            };
            // #738: the `irc` bar is a colour block, so the band is painted as the paragraph's
            // own background rather than per span — an unfilled tail stays blue instead of
            // showing the terminal's default behind a half-width row.
            let bar = Paragraph::new(Line::from(spans));
            let bar = if theme.is_irc() {
                bar.style(Style::default().bg(theme.resolve(Token::StatusBarBg)))
            } else {
                bar
            };
            f.render_widget(bar, bar_rows[0]);
            // #771: line 2 — the context row, drawn only when the bar has a second row to spend.
            // It is fitted by the caller (`context_line` measures the very string it returns) and
            // trimmed again to the row here, so the line can never bleed past the frame. Under
            // `irc` it takes the same full-width band as line 1: a half-width second row under a
            // coloured first one would show the terminal's background on the tail.
            if let Some(line) = bar_rows.get(1) {
                if line.height > 0 {
                    if let Some(text) = self.context_line(line.width as usize) {
                        let ctx = Paragraph::new(Line::from(Span::styled(
                            text,
                            Style::default().fg(theme.resolve(Token::DimDetail)),
                        )));
                        let ctx = if theme.is_irc() {
                            ctx.style(Style::default().bg(theme.resolve(Token::StatusBarBg)))
                        } else {
                            ctx
                        };
                        f.render_widget(ctx, *line);
                    } else if theme.is_irc() {
                        // An empty context row still carries the band, or the bar would end in a
                        // bare terminal-coloured gap under a coloured line 1.
                        f.render_widget(
                            Paragraph::new(Line::from(""))
                                .style(Style::default().bg(theme.resolve(Token::StatusBarBg))),
                            *line,
                        );
                    }
                }
            }
            if let Some(dialog) = &dialog {
                render_dialog_overlay(f, dialog, selected);
            }
            if let Some(rewind) = &rewind {
                render_rewind_overlay(f, rewind, rewind_selected);
            }
            if let Some(picker) = &model_picker {
                render_model_overlay(f, picker, model_selected);
            }
            if let Some(picker) = &session_picker {
                render_session_overlay(f, picker, session_selected);
            }
            if let Some(question) = &question {
                // #792: the layout already reserved `chunks[8]` for it.
                render_question_overlay(f, question, chunks[8]);
            }
            if let Some(confirm) = &mode_confirm {
                render_dialog_overlay(f, confirm, mode_confirm_selected);
            }
            // #847: last, because the menu takes the whole frame.
            if let Some(lines) = &menu_lines {
                render_menu_overlay(f, lines, &theme);
            }
        });
        // #442: send the erase and the frame above to the tty together, as one flush.
        if let (true, Some(writer)) = (deferred_erase, &self.idle_erase) {
            let _ = writer.commit();
        }
    }
}

/// #395: paint the transcript pane into `buf`. The region is CLEARED before the body is drawn:
/// `Paragraph` writes only the graphemes it has, so on a render path that reuses a frame buffer
/// without resetting it, a row that shrinks after a `[note]` line would leave the tail of the
/// longer previous row on screen (`state: budgope`, `…resultsult`).
///
/// `Terminal::swap_buffers` resets the stock backend's next buffer (ratatui 0.29
/// `terminal/terminal.rs`, `swap_buffers`), so on the default `Terminal::draw` path the clear is
/// defense-in-depth and cannot be observed through a `TestBackend` — each frame starts blank there.
/// The regression test therefore drives this function directly with a buffer that already holds a
/// longer row, which is the non-resetting render path this clear defends.
fn paint_transcript_pane(buf: &mut Buffer, area: Rect, rows: Vec<Line<'static>>, scroll: u16) {
    Clear.render(area, buf);
    Paragraph::new(rows)
        .wrap(Wrap { trim: false })
        .scroll((scroll, 0))
        .render(area, buf);
}

/// Clip `text` to `width` columns, ending in `…` when anything was cut (#253).
///
/// Grapheme-naive by design: the dropdown only ever clips a description, and a byte-per-char
/// mistake there costs a stray column rather than a panic.
fn clip(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let head: String = text.chars().take(width.saturating_sub(1)).collect();
    format!("{}\u{2026}", head.trim_end())
}

/// Break `text` into lines of at most `width` columns on word boundaries (#253).
///
/// A word longer than the width is hard-split, so a single long token can never produce a line
/// wider than the box.
fn wrap_words(text: &str, width: usize) -> Vec<String> {
    if width == 0 {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        if !line.is_empty() && line.chars().count() + 1 + word_len > width {
            out.push(std::mem::take(&mut line));
        }
        if word_len > width {
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            let mut rest: Vec<char> = word.chars().collect();
            while rest.len() > width {
                out.push(rest[..width].iter().collect());
                rest = rest[width..].to_vec();
            }
            line = rest.into_iter().collect();
            continue;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        out.push(line);
    }
    if out.is_empty() {
        out.push(String::new());
    }
    out
}

/// Draw `lines` as a centered, bordered overlay titled `title`, bounded by the frame (spec §5
/// framing) — the shared shape of the permission dialog and the rewind picker.
fn render_centered_overlay(f: &mut ratatui::Frame, title: &str, lines: Vec<String>) {
    let area = f.area();
    let width = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1) + 4;
    let width = (width as u16).min(area.width).max(1);
    let height = (lines.len() as u16 + 2).min(area.height).max(1);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines.join("\n"))
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(title)),
        rect,
    );
}

/// Draw `lines` as a centered, bordered overlay titled `title` with the last `sticky` lines pinned
/// to the bottom (T-39, #288). An oversized body is truncated with the **same** `… N more lines`
/// marker the transcript and the plan-exit preview already use, so the question, every option label
/// and the footer can never be pushed off the frame — the user must never be asked to choose
/// between options they cannot see.
///
/// Bodies that already fit take [`render_centered_overlay`] untouched, so the observed §5/§5.1
/// short-body framing does not move by a byte: this is a pure no-op for content that fits.
fn render_centered_overlay_with_sticky(
    f: &mut ratatui::Frame,
    title: &str,
    lines: Vec<String>,
    sticky: usize,
) {
    let area = f.area();
    let inner = area.height.saturating_sub(2) as usize; // the two bordered rows

    // The width is taken from the WHOLE line set, never from what survives truncation: if the box
    // shrank after dropping the widest body line, the sticky tail would re-wrap taller at the new
    // width and overflow the very frame this function exists to keep it inside.
    let width = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1) + 4;
    let width = (width as u16).min(area.width).max(1);
    let inner_width = width.saturating_sub(2).max(1);
    // Rows each line actually occupies at that width, measured with the same `Paragraph::wrap`
    // the renderer draws with — a long body line wraps and must be counted as what it will draw.
    let rows_of = |s: &str| {
        Paragraph::new(s.to_string())
            .wrap(Wrap { trim: false })
            .line_count(inner_width)
            .max(1)
    };

    // The no-op guard is measured in ROWS, not lines: a dialog whose lines fit but whose text
    // wraps is exactly as clipped as one with too many lines, so both must take the sticky path.
    // For a plain short body rows == lines, so this still routes it to the untouched renderer and
    // the observed §5/§5.1 framing keeps its byte shape.
    let total_rows: usize = lines.iter().map(|s| rows_of(s)).sum();
    if total_rows <= inner {
        render_centered_overlay(f, title, lines);
        return;
    }

    let sticky = sticky.min(lines.len());
    let split = lines.len() - sticky;
    let tail: Vec<String> = lines[split..].to_vec();
    let tail_rows: usize = tail.iter().map(|s| rows_of(s)).sum();

    // Degenerate frame: the sticky tail alone is taller than the body area. Show the tail and drop
    // the body outright — a marker line could not fit, and the options are what must be answerable.
    if tail_rows >= inner {
        draw_overlay_at(f, title, tail, width);
        return;
    }

    // One row is reserved for the marker whenever any of the head has to go.
    let budget = inner.saturating_sub(tail_rows + 1);
    let mut out = Vec::new();
    let mut used = 0usize;
    for line in &lines[..split] {
        let rows = rows_of(line);
        if used + rows > budget {
            break;
        }
        used += rows;
        out.push(line.clone());
    }
    let hidden = split - out.len();
    if hidden > 0 {
        out.push(format!("  \u{2026} {hidden} more lines"));
    }
    out.extend(tail);
    draw_overlay_at(f, title, out, width);
}

/// Draw an already-sized overlay at `width`, centring it and clamping its height to the frame.
/// `lines` has been budgeted by the caller, so the height is the rows the paragraph will actually
/// occupy — measuring in lines would undercount a wrapped one and clip the tail again.
fn draw_overlay_at(f: &mut ratatui::Frame, title: &str, lines: Vec<String>, width: u16) {
    let area = f.area();
    let inner_width = width.saturating_sub(2).max(1);
    let rows: usize = lines
        .iter()
        .map(|s| {
            Paragraph::new(s.clone())
                .wrap(Wrap { trim: false })
                .line_count(inner_width)
                .max(1)
        })
        .sum();
    let height = (rows as u16 + 2).min(area.height).max(1);
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let rect = Rect {
        x,
        y,
        width,
        height,
    };
    f.render_widget(Clear, rect);
    f.render_widget(
        Paragraph::new(lines.join("\n"))
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(title)),
        rect,
    );
}

/// Draw the permission dialog as a centered, bordered overlay (spec §5 framing).
fn render_dialog_overlay(f: &mut ratatui::Frame, dialog: &PermissionDialog, selected: usize) {
    // The dialog content: header, title, body, question, options (with the ❯ cursor), footer.
    let mut lines = vec![dialog.header.clone(), dialog.title.clone()];
    lines.extend(dialog.body.iter().cloned());
    lines.push(dialog.question.clone());
    lines.extend(dialog.options_with_cursor(selected));
    lines.push(String::new());
    lines.push(dialog.footer.clone());
    // T-39 (#288): the question, every option and the footer are the STICKY tail — the body before
    // them is what truncates.
    let sticky = 1 + dialog.options.len() + 2; // question + options + blank + footer
    render_centered_overlay_with_sticky(f, "permission", lines, sticky);
}

/// Draw the rewind picker (#232) as a centered, bordered overlay — the numbered checkpoints (with
/// the ❯ cursor), the always-on-screen untracked note, the flagged untracked paths, and the footer.
fn render_rewind_overlay(f: &mut ratatui::Frame, dialog: &RewindDialog, selected: usize) {
    render_centered_overlay(f, "rewind", dialog.lines_with_cursor(selected));
}

/// Draw the `/model` picker (#507) as a centered, bordered overlay — the current model, the
/// selectable rows with the `❯` cursor, and the key footer.
fn render_model_overlay(f: &mut ratatui::Frame, picker: &ModelPicker, selected: usize) {
    render_centered_overlay(f, "model", picker.lines_with_cursor(selected));
}

/// Draw the `/takeover session` picker as a centered overlay (#589).
///
/// The title stays `sessions` in both views: the row below it already says whether this is the
/// list or one session's detail, and a title that changed height would resize the box under the
/// cursor while the operator is reading it.
fn render_session_overlay(f: &mut ratatui::Frame, picker: &SessionPicker, selected: usize) {
    render_centered_overlay(f, "sessions", picker.lines_with_cursor(selected));
}

/// Draw the listings menu (#847) as a FULL-FRAME surface, not a centered card.
///
/// The operator's constraint on the issue is that this must read as a BitchX window, and that means
/// the whole pane: a `Clear` and the menu's own lines, no border of its own (the `-!-` header IS the
/// frame). The shared dialog box would have cost two rows of chrome and centred a table that wants
/// the full width.
///
/// #902: the lines arrive role-tagged (`asset_menu::MenuRole`) because that module compiles without
/// this feature and cannot name a `Style`. The mapping to theme tokens lives HERE, at the drawing
/// edge — the name run is painted loud, the description behind it dim, the selected row in the
/// accent — so the table reads like every other Jack picker instead of a plain ASCII grid.
fn render_menu_overlay(
    f: &mut ratatui::Frame,
    lines: &[crate::asset_menu::MenuLine],
    theme: &Theme,
) {
    use crate::asset_menu::MenuRole;
    let styled: Vec<Line> = lines
        .iter()
        .map(|line| {
            let (role_token, name_token) = match line.role {
                MenuRole::Header => (Token::RoleLabel, Token::RoleLabel),
                MenuRole::Tabs => (Token::Hint, Token::Hint),
                MenuRole::Group => (Token::ToolLine, Token::ToolLine),
                MenuRole::Headings => (Token::Hint, Token::Hint),
                MenuRole::Selected => (Token::DimDetail, Token::SpeakerJack),
                MenuRole::SelectedName => (Token::DimDetail, Token::SpeakerJack),
                MenuRole::Name => (Token::StatusText, Token::StatusText),
                MenuRole::Detail | MenuRole::Blank => (Token::DimDetail, Token::DimDetail),
                MenuRole::Hints => (Token::Hint, Token::Hint),
                MenuRole::Row => (Token::StatusText, Token::StatusText),
            };
            let base = Style::default().fg(theme.resolve(role_token));
            // A table row is one line in two runs: the NAME loud, the rest receding behind it.
            if line.name_len > 0 && line.name_len < line.text.len() {
                let (name, rest) = line.text.split_at(line.name_len);
                Line::from(vec![
                    Span::styled(
                        name.to_string(),
                        Style::default().fg(theme.resolve(name_token)),
                    ),
                    Span::styled(rest.to_string(), base),
                ])
            } else {
                Line::from(Span::styled(line.text.clone(), base))
            }
        })
        .collect();
    let area = f.area();
    f.render_widget(Clear, area);
    f.render_widget(Paragraph::new(styled), area);
}

/// The `AskUserQuestion` dialog's title — the model's first header. The observed frame carried no
/// border of its own, and the chip row plus footer are the frame, so the header stands in for one.
fn question_title(dialog: &QuestionDialog) -> String {
    dialog
        .questions()
        .first()
        .map(|q| q.header.clone())
        .unwrap_or_default()
}

/// The bordered row count `dialog` needs at `width`, WITHOUT the separating rule (#792).
///
/// Measured through the same `Paragraph::wrap` the renderer draws with, against the width the box
/// will actually have, so a long question or option description that re-wraps is counted as the
/// rows it will occupy. The dialog is never clipped: it keeps its own height and the transcript
/// above it is what shrinks.
fn question_region_height(dialog: &QuestionDialog, width: u16) -> u16 {
    let inner_width = width.saturating_sub(2).max(1);
    let rows: usize = dialog
        .lines()
        .iter()
        .map(|line| {
            Paragraph::new(line.clone())
                .wrap(Wrap { trim: false })
                .line_count(inner_width)
                .max(1)
        })
        .sum();
    // `+ 2` are the border rows; every line occupies at least one row, so a dialog is never 0 high.
    (rows as u16).saturating_add(2).max(3)
}

/// Draw the `AskUserQuestion` dialog in the region the layout already reserved below the status
/// bar (#792), NOT as a centered overlay over the transcript.
///
/// The region also carries the rule that separates the dialog from the transcript above. Unlike
/// [`render_centered_overlay`] this paints only inside its own rect, so no transcript row is ever
/// covered.
fn render_question_overlay(f: &mut ratatui::Frame, dialog: &QuestionDialog, area: Rect) {
    let Some(inner) = area.height.checked_sub(1).filter(|h| *h > 0).map(|h| Rect {
        y: area.y + 1,
        height: h,
        ..area
    }) else {
        return;
    };
    f.render_widget(
        Paragraph::new(Line::from("\u{2500}".repeat(area.width as usize))),
        Rect { height: 1, ..area },
    );
    f.render_widget(
        Paragraph::new(dialog.lines().join("\n"))
            .wrap(Wrap { trim: false })
            .block(Block::bordered().title(question_title(dialog))),
        inner,
    );
}

/// #442: the terminal writer, shareable so a whole erase-and-repaint leaves the process in ONE
/// write. [`Terminal::clear`] emits `ESC[2J` through crossterm's `execute!`, which FLUSHES by
/// itself; under `begin` those bytes accumulate here instead, and `commit` releases them together
/// with the frame that follows. Outside a deferred window the writer is transparent, so every other
/// draw behaves exactly as before.
#[derive(Clone)]
pub struct SharedWriter(std::sync::Arc<Mutex<WriterState>>);

struct WriterState {
    out: Stdout,
    buf: Vec<u8>,
    defer: bool,
}

impl SharedWriter {
    fn new(out: Stdout) -> Self {
        Self(std::sync::Arc::new(Mutex::new(WriterState {
            out,
            buf: Vec::new(),
            defer: false,
        })))
    }

    /// Hold writes back (the idle erase is about to be emitted) until [`Self::commit`].
    fn begin(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.defer = true;
    }

    /// Release the held-back bytes to the tty in one write, then flush.
    fn commit(&self) -> std::io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.defer = false;
        // `take` the buffer: the write needs `state.out` mutably, and borrowing another field of
        // the same `MutexGuard` alongside it (through `Deref`) is not a disjoint-field borrow.
        let buf = std::mem::take(&mut state.buf);
        if !buf.is_empty() {
            std::io::Write::write_all(&mut state.out, &buf)?;
        }
        std::io::Write::flush(&mut state.out)
    }
}

impl std::io::Write for SharedWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.defer {
            state.buf.extend_from_slice(bytes);
            Ok(bytes.len())
        } else {
            std::io::Write::write(&mut state.out, bytes)
        }
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if state.defer {
            Ok(())
        } else {
            std::io::Write::flush(&mut state.out)
        }
    }
}

impl TuiUi<CrosstermBackend<SharedWriter>> {
    /// Attach to the real terminal via the crossterm backend, then paint the first frame.
    pub fn crossterm() -> std::io::Result<Self> {
        let ui = Self::attach()?;
        ui.first_frame();
        Ok(ui)
    }

    /// #809: attach to the real terminal but paint NOTHING yet — the caller resolves the theme and
    /// then calls [`Self::first_frame`].
    ///
    /// The banner is coloured from the theme, so painting it inside the constructor put the default
    /// art on screen for a frame before `--theme`/`ui.theme` was read: the old-logo-then-new-logo
    /// flash. Only this concrete-backend impl can offer it (the quiet path needs a real writer), and
    /// `TuiUi::crossterm` stays the one-call form for callers with no theme to resolve.
    pub fn crossterm_quiet() -> std::io::Result<Self> {
        Self::attach()
    }

    fn attach() -> std::io::Result<Self> {
        let writer = SharedWriter::new(std::io::stdout());
        // #513: the FIRST frame paints before the launch has spawned its key reader, so it must
        // not advertise a composer that cannot yet accept keys. `new_starting` draws the inert
        // state; the launch clears it with `set_input_live(true)` once the reader is running.
        // The initial frame inside the constructor paints before the deferral handle exists;
        // attach it after.
        let mut ui = Self::build(CrosstermBackend::new(writer.clone()), false, false);
        ui.idle_erase = Some(writer);
        // #478: a real terminal now pays for every frame it is handed, so hold streamed deltas to
        // ~60 fps. A `TestBackend` keeps `None` and paints every event.
        ui.set_frame_budget(Some(Self::STREAM_FRAME_BUDGET));
        Ok(ui)
    }
}

/// Map a status [`Row`] to styled spans, resolving every [`crate::status::Segment`]'s token through
/// `theme` (T-02). This is the **one** place the row's meanings become terminal colours: the row
/// names no colour itself, and [`TuiUi::draw`] renders exactly this. Pure, so a test can render the
/// same row under two themes and assert they differ only on the overridden tokens (the #12
/// two-theme grid).
fn row_spans(row: &Row, theme: &Theme) -> Vec<Span<'static>> {
    row.segments()
        .iter()
        .map(|s| {
            // #766: a literal shade wins over the token. The spinner's fade is a position on a
            // ramp re-read every frame, not a meaning a theme could hold, so it is carried as the
            // 256-colour index the operator picked rather than a `Token` variant per shade.
            let fg = match s.shade {
                Some(shade) => ratatui::style::Color::Indexed(shade),
                None => theme.resolve(s.token),
            };
            Span::styled(s.text.clone(), Style::default().fg(fg))
        })
        .collect()
}

/// The idle footer, fitted to the row it is drawn in (#295 U4).
///
/// [`crate::keymap::Keymap::composer_hints`] is **exactly 80 columns** at the default bindings,
/// and the live chips — the task-list and background-task keys (#295 gap 4 / gap 2b) — name state
/// the operator cannot otherwise see, so they ride after it. The status row is drawn with **no
/// wrap** (ratatui truncates it), so on an 80-column terminal those chips were simply cut off: a
/// key that works but is never advertised, the dead-key class (#145/T-50) the chips exist to
/// avoid. The same cut took `^D exit` off a 70-column row.
///
/// So the live chips are kept and the base hints yield the room: they are the optional copy, and
/// a clipped `…` is honest about it where a silently missing hint is not. With nothing live the
/// base hints are returned untouched, so a session using neither `TodoWrite` nor background work
/// renders byte-for-byte what it rendered before this change. A row narrower than the bare hints
/// (70 columns) still loses their tail, `^D exit` included — that is the long-standing clipping,
/// not something this function introduces, and the pinned frames depend on the bare text.
///
/// **#813: the exit hint is the exception, and it is not optional copy.** Once anything live takes
/// room, the exit key is the one hint that leaves the operator a way out of a session they are
/// stuck in, and it sat last — so every live chip cut exactly it. It is now reserved first and
/// re-attached after the fitted remainder, so a row with monitors armed still advertises `^D exit`.
/// It yields only when the row cannot hold even that, where the old full clip is unchanged.
fn fit_footer(base: &str, live: &[String], width: usize) -> String {
    if live.is_empty() {
        return base.to_string();
    }
    let chips = live.join(" \u{b7} ");
    // ` · ` before the chips is part of what the row must fit.
    let room = width.saturating_sub(chips.chars().count() + 3);
    let (rest, exit) = split_exit_hint(base);
    let Some(exit) = exit else {
        return format!("{} \u{b7} {chips}", fit_hints(base, room));
    };
    // The exit hint plus its own separator is owed before anything else may use the room.
    let owed = exit.chars().count() + 3;
    if room < owed {
        return format!("{} \u{b7} {chips}", fit_hints(base, room));
    }
    let base = match fit_hints(rest, room - owed) {
        // Nothing survived the reservation: the exit hint alone is still a footer.
        kept if kept.is_empty() => exit.to_string(),
        kept => format!("{kept} \u{b7} {exit}"),
    };
    format!("{base} \u{b7} {chips}")
}

/// Split the exit hint (the trailing ` · `-part ending in ` exit`) off a hint line (#813).
///
/// Keyed on the trailing word, not a fixed key: the hint is derived from the live binding, so a
/// rebound exit key must be reserved under its own name. `None` when no exit hint is bound, and the
/// caller keeps the plain fit.
fn split_exit_hint(hints: &str) -> (&str, Option<&str>) {
    let Some(at) = hints.rfind(" \u{b7} ") else {
        return (
            if hints.ends_with(" exit") { "" } else { hints },
            hints.ends_with(" exit").then_some(hints),
        );
    };
    let (rest, last) = hints.split_at(at);
    let last = &last[" \u{b7} ".len()..];
    if last.ends_with(" exit") {
        (rest, Some(last))
    } else {
        (hints, None)
    }
}

/// The longest ` · `-separated prefix of `hints` that fits `width` cells, with a trailing `…` when
/// anything was dropped. Cutting at a separator keeps every surviving hint whole — a half-written
/// `^C canc` advertises nothing, which is the same dead-key defect one step further in.
fn fit_hints(hints: &str, width: usize) -> String {
    if hints.chars().count() <= width {
        return hints.to_string();
    }
    // One cell for the ellipsis, so the result never itself overflows.
    let budget = width.saturating_sub(1);
    let mut out = String::new();
    let mut used = 0;
    for part in hints.split(" \u{b7} ") {
        let sep = if out.is_empty() { 0 } else { 3 };
        if used + sep + part.chars().count() > budget {
            break;
        }
        if sep > 0 {
            out.push_str(" \u{b7} ");
        }
        out.push_str(part);
        used += sep + part.chars().count();
    }
    if out.is_empty() {
        // Not even the first hint fits: a hard cut beats an empty row, which would read as "this
        // terminal has no keys at all".
        return hints.chars().take(budget).collect();
    }
    out.push('\u{2026}');
    out
}

/// Fit one free-form line to `width`, cutting at a ` · ` separator with a `…`, else at a grace of
/// 12 cells past the budget (a word), else hard (#771, the context line).
///
/// [`fit_hints`] splits on nothing but the separator because a hint is a unit that means nothing
/// half-written. A notice or a tip is prose: dropping all of it the moment it passes the edge
/// would show a lone `…` for a long notice, so the graceful word cut is tried first.
fn fit_line(line: &str, width: usize) -> String {
    if line.chars().count() <= width {
        return line.to_string();
    }
    let budget = width.saturating_sub(1);
    // Take whole ` · `-separated entries while they fit. Recorded as a CHAR count so the slice
    // below is taken by chars, never bytes (a whole entry can be multi-byte: `·` alone is two).
    let mut keep_chars = 0;
    for (i, part) in line.split(" \u{b7} ").enumerate() {
        let sep = if i == 0 { 0 } else { 3 };
        let next = keep_chars + sep + part.chars().count();
        if next > budget {
            break;
        }
        keep_chars = next;
    }
    if keep_chars > 0 {
        let head: String = line.chars().take(keep_chars).collect();
        let head = head.trim_end().trim_end_matches('\u{b7}').trim_end();
        if !head.is_empty() {
            return format!("{head}\u{2026}");
        }
    }
    // No whole entry fits: take the word past the budget, then hard-cut if that is still past it.
    let take = budget.saturating_add(12).min(line.chars().count());
    let head: String = line.chars().take(take).collect();
    match head.rfind(' ') {
        Some(i) if i > 0 => format!("{}\u{2026}", head[..i].trim_end()),
        _ => format!("{}\u{2026}", head.trim_end()),
    }
}

/// Fit rendered `spans` to `width` cells (#771). Measuring a line and then drawing a longer one is
/// the #617 defect one step out; this trims the spans that are actually drawn.
///
/// Spans are kept whole where they fit and the first that overflows is cut — the row's own order
/// puts the monitor/background suffix last, so it is the last thing lost. `ellipsis` is only added
/// on the two-line path: the single-line row keeps its exact historical clipping (ratatui's own
/// truncation at the edge), so `ui.status_lines=1` frames cannot move.
fn fit_spans(spans: Vec<Span<'static>>, width: usize, ellipsis: bool) -> Vec<Span<'static>> {
    let total: usize = spans.iter().map(|s| s.content.chars().count()).sum();
    if total <= width {
        return spans;
    }
    let mut out: Vec<Span<'static>> = Vec::with_capacity(spans.len());
    let mut used = 0;
    for span in spans {
        let len = span.content.chars().count();
        // One cell of headroom for the ellipsis itself, so the cut result never overflows.
        let room = if ellipsis {
            width.saturating_sub(used).saturating_sub(1)
        } else {
            width.saturating_sub(used)
        };
        if len <= room {
            used += len;
            out.push(span);
            continue;
        }
        let head: String = span.content.chars().take(room).collect();
        if !head.is_empty() {
            out.push(Span::styled(head, span.style));
        }
        break;
    }
    if ellipsis {
        // Drop the ` · ` a cut leaves dangling, then mark the truncation. Popped by INDEX: an
        // `out.last_mut()` borrow cannot coexist with the `out.pop()`/`out.len()` the search needs.
        while out.len() > 1
            && out.last().is_some_and(|s| {
                s.content
                    .trim_end()
                    .trim_end_matches('\u{b7}')
                    .trim_end()
                    .is_empty()
            })
        {
            out.pop();
        }
        if let Some(last) = out.last_mut() {
            let trimmed = last
                .content
                .trim_end()
                .trim_end_matches('\u{b7}')
                .trim_end()
                .to_string();
            last.content = format!("{trimmed}\u{2026}").into();
        }
    }
    out
}

/// Cut `text` to at most `room` cells, marking the cut with a trailing `…` (#771).
///
/// The `…` is counted INSIDE the budget and lands on the last visible cell, so the result never
/// overflows the row it was measured against. Trailing space goes first — a cut that kept the
/// blank after a field and then dropped the mark would look fitted, not cut — and a `room` of
/// zero draws nothing rather than a lone `…` wider than its cell.
fn fit_chars(text: &str, room: usize) -> String {
    let len = text.chars().count();
    if len <= room {
        return text.to_string();
    }
    if room == 0 {
        return String::new();
    }
    let head: String = text.chars().take(room - 1).collect();
    format!("{}\u{2026}", head.trim_end())
}

/// #835: how many frames the marquee holds still at each end — `45/ANIM_FPS` at the load
/// animation's own 30 fps, the ~1.5 s the issue asks a reader be given to read the start or the end.
pub(crate) const MARQUEE_HOLD_FRAMES: u8 = 45;

/// #835: the narrowest window the message is ever squeezed to. Below this a slice is too short to
/// read a word of, and the row is better spent on the lead than on three rolling characters.
pub(crate) const MARQUEE_MIN_COLUMNS: usize = 12;

/// #835: frames per scrolled column. At 30 fps this is ~9 columns a second, the issue's "readable
/// pace (~8-10 cols/s)". Three rather than ten: at ten the earlier value scrolled at 3 cols/s.
pub(crate) const MARQUEE_FRAMES_PER_COLUMN: u8 = 3;

/// #835: the visible slice of an overflowing notice at marquee `frame`, as a ping-pong over the
/// text: hold [`MARQUEE_HOLD_FRAMES`] at the start, advance one column every
/// [`MARQUEE_FRAMES_PER_COLUMN`], hold the same at the end, then scroll back and repeat.
///
/// Pure and frame-indexed rather than elapsed-time-indexed, so a render test can step it with
/// [`TuiUi::marquee_tick`] and assert the tail arrives and the head returns. The offset is derived,
/// never stored, so a message change (which resets the counter) and a clear need no cleanup here.
///
/// The span is cut on HEAD and TAIL: a bare `skip(offset)` would let a long notice overflow the
/// row again the moment the tail is reached, which is the cut this issue exists to remove.
#[must_use]
fn marquee_window(text: &str, width: usize, frame: u64) -> (String, bool, bool) {
    let len = text.chars().count();
    if width == 0 {
        return (String::new(), false, false);
    }
    if len <= width {
        return (text.to_string(), false, false);
    }
    // `travel` is measured against the BODY room, not `width`: the two `…` marks are spent out of
    // the same budget below, so travelling to `len - width` left the final `marks` characters
    // permanently unreachable — the window stopped two short of the end it exists to show.
    let room = width.saturating_sub(2).max(1);
    let travel = len.saturating_sub(room) as u64;
    let leg = MARQUEE_HOLD_FRAMES as u64 + travel * MARQUEE_FRAMES_PER_COLUMN as u64;
    let at = frame % (leg * 2);
    let offset = if at < MARQUEE_HOLD_FRAMES as u64 {
        0
    } else if at < leg {
        (at - MARQUEE_HOLD_FRAMES as u64) / MARQUEE_FRAMES_PER_COLUMN as u64
    } else {
        let back = at - leg;
        if back < MARQUEE_HOLD_FRAMES as u64 {
            travel
        } else {
            travel.saturating_sub(
                (back - MARQUEE_HOLD_FRAMES as u64) / MARQUEE_FRAMES_PER_COLUMN as u64,
            )
        }
    };
    let offset = offset.min(travel);
    let head = offset > 0;
    let tail = offset < travel;
    let start = offset as usize;
    // The `…` markers are taken OUT of the window budget, so the slice plus its marks fits `width`.
    let room = width
        .saturating_sub(usize::from(head) + usize::from(tail))
        .max(1);
    let body: String = text.chars().skip(start).take(room).collect();
    let mut out = String::with_capacity(room + 2);
    if head {
        out.push('\u{2026}');
    }
    out.push_str(&body);
    if tail {
        out.push('\u{2026}');
    }
    (out, head, tail)
}

/// Replace the last span's tail with a `…` (#771) — the idle row's marker when a field was shed.
///
/// Nothing is popped: the mark stands where the missing field would have been, so a row that lost
/// its whole tail reads as cut rather than as a bar that simply ended. A row with no spans at all
/// gets the bare mark.
fn cut_mark(spans: &mut Vec<Span<'static>>) {
    match spans.last_mut() {
        Some(last) => {
            let trimmed = last
                .content
                .trim_end()
                .trim_end_matches('\u{b7}')
                .trim_end();
            last.content = format!("{trimmed}\u{2026}").into();
        }
        None => spans.push(Span::raw("\u{2026}")),
    }
}

/// The composer prompt's colour, by **input mode** (spec §9.2, T-42).
///
/// A leading `!` makes the line a **shell command** run in-session rather than a prompt sent to
/// the Assistant, and the prompt signals the switch by changing colour — `Yellow` in shell mode,
/// `Green` (the ordinary prompt) otherwise. The test is the same one the key reader uses to route
/// the submission (`text.trim_start().strip_prefix('!')`), so the colour can never advertise a
/// mode the dispatcher did not take: leading whitespace is ignored on both sides.
/// #354: whether the composer's text puts it in shell mode — the same test the dispatcher uses
/// (`text.trim_start().strip_prefix('!')`), so the prompt cannot advertise a mode the key reader
/// would not take.
fn shell_mode(composer: &str) -> bool {
    composer.trim_start().starts_with('!')
}

/// #354: the shell-form prompt's user/host separator. `〄` (U+3004, JAPANESE INDUSTRIAL STANDARD
/// SYMBOL) is the operator's choice for the default rendition; it is a double-width CJK glyph.
const SHELL_SEP_PRIMARY: &str = "\u{3004}";
/// #354: the fallback separator for the 16-colour and mono renditions, which may not carry the
/// double-width JIS mark.
const SHELL_SEP_FALLBACK: &str = "@";

/// #354: the cwd as a shell prompt shows it — `~` for the operator's home and `~/sub/dir` under it,
/// otherwise the full path. A prefix replacement rather than a substring one, so `/home/u2` is not
/// mistaken for `/home/u`.
fn shell_display_cwd(cwd: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home {
        if let Ok(rest) = cwd.strip_prefix(home) {
            if rest.as_os_str().is_empty() {
                return "~".to_string();
            }
            return format!("~/{}", rest.display());
        }
    }
    cwd.display().to_string()
}

/// #354: the shell-form prompt lead — `user〄host:~/cwd$ ` in the usual shell colours (user and
/// host green, the path blue, the `$` plain), with the separator measured through ratatui's own
/// unicode-width so the parked cursor and click hit test agree with the cells actually painted.
///
/// The 16-colour and mono renditions fall back to `@` for the separator, which is one cell instead
/// of two; the returned width is the measured sum of every span, never a char count.
fn shell_prompt_spans(
    user: &str,
    host: &str,
    cwd: &Path,
    home: Option<&Path>,
    rendition: crate::splash::Rendition,
    theme: &Theme,
) -> (Vec<Span<'static>>, u16) {
    let sep = if rendition == crate::splash::Rendition::Primary {
        SHELL_SEP_PRIMARY
    } else {
        SHELL_SEP_FALLBACK
    };
    let green = Style::default().fg(theme.resolve(Token::Success));
    let blue = Style::default().fg(theme.resolve(Token::CodeKeyword));
    let plain = Style::default().fg(theme.resolve(Token::StatusText));
    let path = shell_display_cwd(cwd, home);
    let spans = vec![
        Span::styled(format!("{user}{sep}{host}"), green),
        Span::styled(":", plain),
        Span::styled(path, blue),
        Span::styled("$ ", plain),
    ];
    let width = spans
        .iter()
        .map(|s| s.width())
        .sum::<usize>()
        .min(u16::MAX as usize) as u16;
    (spans, width)
}

/// #354: the composer text as the shell-form prompt displays it — the mode-switching `!` is the
/// prompt's own business, not part of the command line, so it is dropped from what is painted.
/// Returns the display text and the char index of the removed `!` (so a caret after it can be
/// shifted back by one cell); `None` outside shell mode.
fn shell_composer_display(composer: &str) -> Option<(String, usize)> {
    let ws = composer.chars().take_while(|c| c.is_whitespace()).count();
    if composer.chars().nth(ws) != Some('!') {
        return None;
    }
    let mut shown = String::with_capacity(composer.len().saturating_sub(1));
    for (i, c) in composer.chars().enumerate() {
        if i != ws {
            shown.push(c);
        }
    }
    Some((shown, ws))
}

/// #354: the transcript echo of a shell command — the body without the leading `!` and the
/// whitespace the dispatcher trims, so a `!` run reads like a terminal line under the shell
/// prompt. `None` for an ordinary turn.
fn shell_echo_body(text: &str) -> Option<String> {
    let body = text.trim_start().strip_prefix('!')?;
    Some(body.trim_start().to_string())
}

/// Map a composer caret (a **char** index) to its `(line, column)` — both char counts — for a
/// multiline buffer (T-11). `line` is the 0-based physical line and `column` the char offset within
/// it; both are what the renderer needs to park the terminal cursor, and they mirror
/// [`crate::composer::Composer::line_col`]. An index past the end clamps to the last position.
fn caret_line_col(text: &str, caret: usize) -> (usize, usize) {
    let mut line = 0usize;
    let mut col = 0usize;
    for (i, c) in text.chars().enumerate() {
        if i >= caret {
            break;
        }
        if c == '\n' {
            line += 1;
            col = 0;
        } else {
            col += 1;
        }
    }
    (line, col)
}

/// #738: the display width of the composer's prompt lead on `theme` — `2` for the `❯ `
/// (chevron + space) every other theme draws, the full `[<nick>] > ` label under the opt-in `irc`
/// theme. The click hit test ([`TuiUi::click_composer`]) and the terminal cursor parked at draw
/// time both ask here, so neither can disagree with what the renderer actually painted.
fn composer_lead_width(theme: &Theme, nick: &str) -> u16 {
    if theme.is_irc() {
        crate::irc::prompt_label(nick).chars().count() as u16
    } else {
        2
    }
}

/// The wrapped height (in terminal rows) of one transcript line at `width` (T-20/T-22). Uses the
/// same `Paragraph::wrap`/`line_count` measure the renderer draws with, at the same pane width, so
/// the cached total matches the wrapped rows the paragraph would occupy. Always at least 1: an
/// empty line still occupies a row.
fn wrapped_height(line: &Line<'static>, width: u16) -> u16 {
    let rows = Paragraph::new(line.clone())
        .wrap(Wrap { trim: false })
        .line_count(width.max(1));
    rows.max(1) as u16
}

/// The logical-line slice the viewport shows, plus the wrapped-row scroll to apply inside it
/// (T-20/T-22). `heights[i]` is the wrapped height of transcript line `i`, `view` the pane height
/// in rows, `back` how many rows up from the tail the view sits. Returns `(start, end, scroll)`:
/// render `transcript[start..end]` and scroll it by `scroll` rows.
///
/// This is the windowed form of the old `whole-transcript` computation (`tail = total - view;
/// offset = tail - back`) — the returned slice begins exactly at the line containing wrapped row
/// `offset`, and `scroll` is how far into that line the view starts, so the drawn frame is the
/// same, built from O(viewport) lines instead of O(history).
fn viewport_window(heights: &[u16], view: u16, back: u16) -> (usize, usize, u16) {
    let view = view as usize;
    if view == 0 || heights.is_empty() {
        return (0, 0, 0);
    }
    let total: usize = heights.iter().map(|h| *h as usize).sum();
    let tail = total.saturating_sub(view);
    let offset = tail.saturating_sub(back as usize);
    let mut cum = 0usize; // wrapped rows before line `idx`
    let mut start = heights.len();
    let mut start_cum = 0usize;
    let mut end = heights.len();
    for (idx, h) in heights.iter().enumerate() {
        let h = *h as usize;
        if start == heights.len() && cum + h > offset {
            start = idx;
            start_cum = cum;
        }
        if start != heights.len() {
            end = idx + 1;
            if cum + h >= offset + view {
                break;
            }
        }
        cum += h;
    }
    if start == heights.len() {
        // `offset` is at or past the end (e.g. an empty-ish transcript): nothing to show.
        return (heights.len(), heights.len(), 0);
    }
    (start, end, (offset - start_cum) as u16)
}

/// The jump-to-live pill's label (#343): short, lowercase, terminal-native.
const PILL_LABEL: &str = "\u{2193} back to live \u{b7} ctrl+End";

/// How many rows past the pane edge a drag has reached (#351): `0` for the first row outside the
/// pane, growing by one for each row beyond that. `row` is the absolute terminal cell; `top` says
/// which edge, and `first`/`last` are the pane's own first and last drawn rows.
fn edge_distance(top: bool, first: u16, last: u16, row: u16) -> u16 {
    if top {
        // `row < first` here, so the first row past the edge (`first - 1`) is distance 0.
        first.saturating_sub(1).saturating_sub(row)
    } else {
        // `row > last` here, so the first row past the edge (`last + 1`) is distance 0.
        row.saturating_sub(last).saturating_sub(1)
    }
}

/// The number of transcript rows one held-drag event scrolls (#351) — the speed grows with the
/// distance past the edge, so a pointer dragged well outside the pane crosses a long transcript
/// quickly while one resting just past the boundary still creeps a row at a time. The growth is
/// linear and capped: drag events arrive many per second, so a faster curve would fling the
/// transcript past the operator's intent, and a pointer parked far outside the pane must not jump
/// the whole thing in one event.
fn edge_scroll_step(distance: u16) -> isize {
    const MAX_STEP: u16 = 10;
    // `saturating_add` because the cap is reached long before the distance wraps.
    distance.saturating_add(1).min(MAX_STEP) as isize
}

/// A selection's endpoints in reading order — top-left first — so every consumer (copy, tint)
/// agrees which corner is the start. [`SelectionPoint`]'s derived order is exactly reading order.
fn ordered_selection(sel: Selection) -> (SelectionPoint, SelectionPoint) {
    if sel.anchor <= sel.focus {
        (sel.anchor, sel.focus)
    } else {
        (sel.focus, sel.anchor)
    }
}

/// The rows a selection covers, mapped onto the rows drawn for it: the first at or after the
/// anchor, the last at or before the focus (#351). Endpoints are transcript coordinates, so a
/// caller holding only the visible window clamps to the nearest drawn row in reading order instead
/// of losing the selection.
fn selected_row_span(
    rows: &[SelectionRow],
    a: SelectionPoint,
    b: SelectionPoint,
) -> Option<(usize, usize)> {
    if rows.is_empty() {
        return None;
    }
    let first = rows
        .iter()
        .position(|row| (row.line, row.wrap) >= (a.line, a.wrap))
        .unwrap_or(rows.len() - 1);
    let last = rows
        .iter()
        .rposition(|row| (row.line, row.wrap) <= (b.line, b.wrap))
        .unwrap_or(0);
    Some((first, last.max(first)))
}

/// The text a row span covers (#343): the cells between the endpoints, joined as the screen was
/// written — a soft-wrapped line stays **one** line, and a wrap at whitespace keeps its word
/// separator. Rows come from the transcript pane (or a re-render of the selected lines), so the
/// composer and the status/footer row can never leak into a copy.
fn join_rows(rows: &[SelectionRow], a: &SelectionPoint, b: &SelectionPoint) -> String {
    let Some((first, last)) = selected_row_span(rows, *a, *b) else {
        return String::new();
    };
    let mut out = String::new();
    // Whether the previous row's selected piece ran to the pane's right edge. A wrap there broke a
    // word (no separator to restore); a wrap short of it broke at whitespace, which the display
    // consumed, so a single space is put back.
    let mut prev_reached_edge = false;
    for (i, r) in (first..=last).enumerate() {
        let row = &rows[r];
        let mut start = if (row.line, row.wrap) == (a.line, a.wrap) {
            a.col as usize
        } else {
            0
        };
        // #295/U8/#584: a fold continuation repeats the answer's gutter glyph, which the renderer —
        // not the author — put there. Only the row that actually CARRIES that prefix (a fold line's
        // first screen row) may drop it; a pane-width soft wrap inside the same fold line has no
        // gutter and must not lose its first two characters. Dropped only when the row's own left
        // edge is selected, so a drag that starts inside the gutter still copies what was pointed at.
        if row.fold.is_continuation() && row.wrap == 0 && start == 0 {
            start = JACK_GUTTER_WIDTH;
        }
        let end = if (row.line, row.wrap) == (b.line, b.wrap) {
            (b.col as usize + 1).min(row.cells.len())
        } else {
            row.cells.len()
        };
        if i > 0 {
            // #295/U8/#584: how a fold line rejoins the row above it depends on the break the
            // renderer took, which travels with the row as a [`FoldKind`]:
            //   * `Hard` — the budget split a token with no whitespace in it, so nothing was
            //     consumed and nothing may be restored. Adding a space here would corrupt the token;
            //     omitting one is what keeps a long machine token ONE line through OSC 52 (#343).
            //   * `Word` — the break landed on a run of whitespace and the renderer consumed it, so
            //     the operator read the two rows as one sentence. Exactly one space is restored —
            //     not "whatever the row's edge looks like", because the break's own kind is the
            //     authority and a `prev_reached_edge` heuristic is about SOFT wraps.
            //   * `Line` — an ordinary row: a newline before it, or the soft-wrap space rule.
            // A soft wrap INSIDE any of these fold lines is still an ordinary wrap, so `wrap > 0`
            // takes the separator rules regardless of kind.
            let kind = if row.wrap == 0 {
                row.fold
            } else {
                FoldKind::Line
            };
            match kind {
                FoldKind::Hard => {}
                FoldKind::Word => out.push(' '),
                FoldKind::Line => {
                    if row.continuation && !prev_reached_edge {
                        out.push(' ');
                    } else if !row.continuation {
                        out.push('\n');
                    }
                }
            }
        }
        let mut piece = String::new();
        for cell in row.cells.get(start..end).unwrap_or(&[]) {
            if *cell != CELL_CONTINUATION {
                piece.push(*cell);
            }
        }
        let trimmed = piece.trim_end_matches(' ');
        out.push_str(trimmed);
        // "Reached the edge" means the TEXT did: a row whose text stops early has blank padding,
        // and the wrap broke at whitespace (restore a space on the next row); a row whose text runs
        // to the last cell was broken mid-word (join directly).
        prev_reached_edge = end >= row.cells.len() && trimmed.len() == piece.len();
    }
    out
}

/// The OSC 52 sequence that puts `text` on the terminal's clipboard (#343).
fn osc52(text: &str) -> Vec<u8> {
    let encoded = base64_encode(text.as_bytes());
    let mut seq = Vec::with_capacity(encoded.len() + 8);
    seq.extend_from_slice(b"\x1b]52;c;");
    seq.extend_from_slice(encoded.as_bytes());
    seq.push(0x07);
    seq
}

/// Minimal standard-alphabet Base64 — OSC 52's payload encoding. Kept local (no new dependency)
/// and unit-tested against the RFC 4648 vectors.
fn base64_encode(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// A system clipboard tool to also feed, when one is installed (#343). OSC 52 is the primary path;
/// this is the fallback for a terminal that drops it.
fn clipboard_tool() -> Option<(&'static str, &'static [&'static str])> {
    const TOOLS: &[(&str, &[&str])] = &[
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
    ];
    TOOLS.iter().copied().find(|pair| command_in_path(pair.0))
}

/// Whether `cmd` is an executable file on `PATH`.
fn command_in_path(cmd: &str) -> bool {
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| is_executable(&dir.join(cmd))))
        .unwrap_or(false)
}

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// Upper bound on cached Markdown blocks (**T-29**). A long session accumulates one entry per
/// block it has ever drawn; the cap keeps memory flat by dropping the whole set when it is
/// reached. A drop is only a re-render cost, never a change in output.
const MARKDOWN_CACHE_CAP: usize = 512;

/// Parsed-Markdown cache keyed by **source string** (**T-29**, spec §6.1): a block whose text is
/// unchanged between streaming re-renders is not re-lexed — its already-styled lines are cloned
/// back out instead. While a turn streams, only the block at the tail changes, so each delta
/// costs a re-parse of that block and a lookup for everything before it.
///
/// The key carries the **block kind** and, for a fence, its language: identical text renders
/// differently as prose, a table row, or code in a named language, so the source alone is not a
/// key. The cache is per-renderer, and [`TuiUi::set_theme`] empties it — fenced-code lines carry
/// resolved theme colours, so a stale entry would survive a theme swap otherwise.
#[derive(Default)]
struct MarkdownCache {
    entries: HashMap<String, Vec<Line<'static>>>,
    /// Test-only counts: a pty cannot observe a re-lex, so the cache's own hit/miss split is
    /// what the T-29 unit tests assert. Compiled out of the shipping build.
    #[cfg(test)]
    hits: usize,
    #[cfg(test)]
    misses: usize,
}

impl MarkdownCache {
    /// The cached lines for `key`, rendering and storing them on a miss.
    fn get_or_render(
        &mut self,
        key: String,
        render: impl FnOnce() -> Vec<Line<'static>>,
    ) -> Vec<Line<'static>> {
        if let Some(lines) = self.entries.get(&key) {
            // Clone first: the accounting takes `&mut self`, which cannot overlap the
            // `&self.entries` borrow that `lines` holds.
            let lines = lines.clone();
            self.note_hit();
            return lines;
        }
        let lines = render();
        self.note_miss();
        if self.entries.len() >= MARKDOWN_CACHE_CAP {
            self.entries.clear();
        }
        self.entries.insert(key, lines.clone());
        lines
    }

    /// Test-only accounting. The shipping build keeps an empty counterpart rather than
    /// annotating the call sites: `#[cfg]` is not stable on an expression statement (E0658).
    #[cfg(test)]
    fn note_hit(&mut self) {
        self.hits += 1;
    }

    #[cfg(not(test))]
    fn note_hit(&mut self) {}

    #[cfg(test)]
    fn note_miss(&mut self) {
        self.misses += 1;
    }

    #[cfg(not(test))]
    fn note_miss(&mut self) {}

    /// Forget every block — a theme change re-hues fenced code, so cached lines are stale.
    fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Whether a transcript row is a **user** row in the classic-client (`toxic`/`irc`) shape (#795).
///
/// The default theme names its user turn with the `operator@jack ❯ ` wordmark, which is a literal
/// [`USER_PROMPT`] and so is matched above. The classic theme names it differently — `[hh:mm]
/// <nick> text` for the turn, an indent-only row for each continued line (#738) — and neither is
/// that constant, so the band would have been dropped on every user turn under the SHIPPED
/// default. That is the hue half of #319 (`check_speaker_colour` grades it on the settled frame),
/// so the recognition has to follow the theme rather than the theme's absence.
///
/// The body is the tell: [`Token::SpeakerUser`] is used for the operator's words and nothing else
/// — the composer lead, and every line of a user turn in both shapes — so no row of Jack's reply
/// can be caught. A continuation line is drawn with the same style and so is caught too, however
/// many lines the turn spans.
fn is_nick_user_row(line: &Line<'static>, theme: &Theme) -> bool {
    if !theme.is_irc() {
        return false;
    }
    let user = theme.resolve(Token::SpeakerUser);
    line.spans.iter().any(|s| s.style.fg == Some(user))
}

/// #319: expand a stored transcript row into its drawn form.
///
/// Two shapes are width-dependent and are therefore stored as markers: the exchange rule (one
/// glyph, stretched to the pane) and the user band (padded to the pane with the band's
/// background). The wrapped-height cache measures the STORED row, so both expansions must stay
/// exactly one row at the same width — the rule is cut to `width` and the band glue never passes
/// it, which is why neither can be pre-expanded at push time.
fn decorate_row(line: Line<'static>, width: u16, theme: &Theme) -> Line<'static> {
    let width = width as usize;
    let Some(first) = line.spans.first() else {
        return line;
    };
    if line.spans.len() == 1 && first.content == EXCHANGE_RULE {
        return Line::from(Span::styled(
            "\u{2500}".repeat(width.max(1)),
            Style::default().fg(theme.resolve(Token::Rule)),
        ));
    }
    let is_user = first.content.starts_with(USER_PROMPT)
        || first.content == USER_CONT
        || is_nick_user_row(&line, theme);
    // NO_COLOR: the glyphs alone already separate the speakers (the prompt wordmark for the user,
    // the gutter bar for Jack); a reverse-video wash would fight the terminal's own palette.
    if !is_user || theme.is_mono() {
        return line;
    }
    let band = theme.resolve(Token::UserBand);
    let used: usize = line.spans.iter().map(|s| s.content.chars().count()).sum();
    let mut spans: Vec<Span<'static>> = line
        .spans
        .into_iter()
        .map(|mut span| {
            span.style = span.style.bg(band);
            span
        })
        .collect();
    if used < width {
        spans.push(Span::styled(
            " ".repeat(width - used),
            Style::default().bg(band),
        ));
    }
    Line::from(spans)
}

/// Jack's startup mark — the committed splash art on a roomy frame, a one-line wordmark on a
/// narrow one, and nothing when the frame is too short to hold it without squeezing the transcript.
///
/// #773: the art is a DATA ASSET ([`crate::splash`]), not a `&'static str` array welded into this
/// function. It carries its own shading, palette and provenance and is reproducible from a
/// generator script; a rendition (256-colour, 16-colour or mono) is chosen once at the launch seam
/// and passed in, so the renderer never reads the environment. The three renditions share one grid,
/// so picking one changes the hue, never the shape.
///
/// A frame narrower than [`crate::splash::ART_MIN_WIDTH`] gets the one-row
/// [`crate::splash::COMPACT`] mark instead — worthlessly narrow art is worse than a word. Between
/// that and [`crate::splash::ART_WIDTH`] the picture is CLIPPED rather than reflowed, which is the
/// module's own rule: the art is a picture, and a reflowed picture is a different picture.
fn banner_lines(
    width: u16,
    height: u16,
    theme: &Theme,
    rendition: crate::splash::Rendition,
    health: Option<&str>,
) -> Vec<Line<'static>> {
    if width < 40 || height < 24 {
        return Vec::new();
    }
    // #798: the memory verdict, in the dim detail token the splashes use for facts. Set BEFORE the
    // frame is measured so a warning row is never the row the frame squeezes out — the whole point
    // is that it is read before the first prompt.
    let health_row = |width: u16| -> Option<Line<'static>> {
        let line = health.map(str::trim).filter(|l| !l.is_empty())?;
        let text: String = line.chars().take(width as usize).collect();
        Some(Line::from(Span::styled(
            text,
            Style::default().fg(theme.resolve(Token::DimDetail)),
        )))
    };
    if width < crate::splash::ART_MIN_WIDTH {
        let style = Style::default().fg(theme.resolve(Token::SpeakerJack));
        let mut rows = vec![Line::from(Span::styled(crate::splash::COMPACT, style))];
        rows.extend(health_row(width));
        return rows;
    }
    let mut rows: Vec<Line<'static>> = crate::splash::rows(rendition)
        .into_iter()
        .map(|row| {
            // A transparent cell still occupies its column: the art's offsets are part of the
            // picture, so a space is emitted rather than dropped and the shading stays aligned.
            let spans: Vec<Span<'static>> = row
                .into_iter()
                .map(|cell| match cell {
                    None => Span::raw(" "),
                    Some(cell) => {
                        let mut style = Style::default();
                        // #809: the cell's own literal colour where the rendition carried one, so
                        // the approved art is drawn as approved rather than re-mapped by role.
                        if let Some(color) = cell.color(theme) {
                            style = style.fg(color);
                        }
                        if cell.attr.bold {
                            style = style.add_modifier(Modifier::BOLD);
                        }
                        if cell.attr.dim {
                            style = style.add_modifier(Modifier::DIM);
                        }
                        Span::styled(cell.glyph.to_string(), style)
                    }
                })
                .collect();
            Line::from(spans)
        })
        .collect();
    rows.extend(health_row(width));
    rows
}

/// #809: the one-row mark drawn once the session has text (or under `ui.splash: compact`).
///
/// Exactly one row of banner plus, when the startup vitals pass measured a verdict, its detail row.
/// The art is never drawn here: repeating a tall picture above a live conversation is the defect.
/// Below `ART_MIN_WIDTH` the compact mark is all the default art had anyway, so the mark is the same
/// string on both paths — only the `irc` theme spells it lower-case.
fn compact_banner(
    width: u16,
    height: u16,
    theme: &Theme,
    health: Option<&str>,
) -> Vec<Line<'static>> {
    // The SAME frame floor as the art ([`banner_lines`]): `gate101` pins six rows as the first
    // height where the transcript still gets its one row, and a mark drawn below that would take
    // the only one back. Where the art is suppressed the mark is too.
    //
    // #809: the `irc` art is 4 rows, so its floor is the mark's own (`MIN_SPLASH_HEIGHT`); the flat
    // 24 belongs to the 9-row default art and would suppress the `irc` mark needlessly.
    let floor = if theme.is_irc() {
        crate::splash::MIN_SPLASH_HEIGHT
    } else {
        24
    };
    if width < 40 || height < floor {
        return Vec::new();
    }
    let mark = if theme.is_irc() {
        crate::splash::IRC_COMPACT
    } else {
        crate::splash::COMPACT
    };
    let clip = |text: &str| -> String { text.chars().take(width as usize).collect() };
    let mut rows = vec![Line::from(Span::styled(
        clip(mark),
        Style::default().fg(theme.resolve(Token::SpeakerJack)),
    ))];
    if let Some(line) = health.map(str::trim).filter(|l| !l.is_empty()) {
        let text: String = line.chars().take(width as usize).collect();
        rows.push(Line::from(Span::styled(
            text,
            Style::default().fg(theme.resolve(Token::DimDetail)),
        )));
    }
    rows
}

/// #760 / #773 / #809: the `irc` theme's startup splash — the committed braille wordmark and the
/// `-!-` info lines a classic client printed beside its banner.
///
/// The art is a DATA ASSET ([`crate::splash`]), not a `&'static str` array welded into this
/// function: it carries its own shading, palette and provenance and is reproducible from a
/// generator script. The approved v3 art is embedded verbatim — this never re-letters it.
///
/// Fit rules (the issue's): a frame under [`crate::splash::IRC_ART_MIN_WIDTH`] gets the one-row
/// [`crate::splash::IRC_COMPACT`] mark, and a frame too short or too narrow for even that draws
/// nothing. The art still needs [`crate::splash::IRC_ART_CHROME`] rows of chrome left over; a
/// shorter frame takes the compact mark rather than squeezing the conversation out.
/// From [`crate::splash::SIDE_BY_SIDE_MIN_WIDTH`] up, the info lines sit in a column to the RIGHT of
/// the art and the splash costs only the art's height in rows; on a narrower frame they fall back
/// below it. Every line is clipped to the width it is given here rather than relying on the pane to
/// mask it, so "fits" is a fact the renderer guarantees.
// The eight arguments are the frame it fits into (width, height), the theme and rendition, and the
// four facts every info line names (version, model, session, cwd) — a bundling struct for one call
// site would only move the names, so the arity is allowed rather than restructured.
#[allow(clippy::too_many_arguments)]
fn irc_banner_lines(
    width: u16,
    height: u16,
    theme: &Theme,
    rendition: crate::splash::Rendition,
    version: &str,
    model: &str,
    session: &str,
    cwd: &str,
    health: Option<&str>,
    anim: Option<&crate::splash::Overlay>,
) -> Vec<Line<'static>> {
    // The height floor is the art's own: a frame too short to hold the wordmark plus its chrome
    // takes the compact mark, not nothing. Width is handled below, where the mark is chosen.
    if height < crate::splash::MIN_SPLASH_HEIGHT {
        return Vec::new();
    }
    let dim = Style::default().fg(theme.resolve(Token::DimDetail));
    let clip = |text: &str| -> String { text.chars().take(width as usize).collect() };
    let info = crate::irc::banner_info(version, model, session, cwd, health);
    // 4 rows fit any frame that has the height floor; a frame past it still takes the mark.
    let art_fits_height =
        height >= crate::splash::IRC_ART_HEIGHT as u16 + crate::splash::IRC_ART_CHROME;
    if width < crate::splash::IRC_ART_MIN_WIDTH || !art_fits_height {
        // Too narrow for the art, or a frame too short to hold it beside the chrome: the one-row
        // mark in Jack's own green, then the facts below it.
        let mut rows: Vec<Line<'static>> = vec![Line::from(Span::styled(
            clip(crate::splash::IRC_COMPACT),
            Style::default().fg(theme.resolve(Token::SpeakerJack)),
        ))];
        rows.push(Line::from(""));
        for line in info {
            rows.push(Line::from(Span::styled(clip(&line), dim)));
        }
        return rows;
    }
    // The load animation, applied as a sparse overlay. `swept` brightens a cell the light band is
    // crossing while keeping its glyph; `bubbles` draws into the strip beside the art. Both are keyed
    // by (col, row), so the cost is the overlay's own size and never the frame's.
    let mut swept: std::collections::HashMap<(usize, usize), u8> = std::collections::HashMap::new();
    let mut bubbles: std::collections::HashMap<(usize, usize), (char, u8)> =
        std::collections::HashMap::new();
    if let Some(anim) = anim {
        for (col, row, colour) in &anim.swept {
            swept.insert((*col, *row), *colour);
        }
        for (col, row, glyph, colour) in &anim.bubbles {
            bubbles.insert((*col, *row), (*glyph, *colour));
        }
    }
    // A transparent cell still occupies its column: the art's offsets are part of the picture, so a
    // space is emitted rather than dropped and the shading stays aligned.
    let cell_span = |cell: Option<crate::splash::Cell>, lit: Option<u8>| -> Span<'static> {
        match cell {
            None => Span::raw(" "),
            Some(cell) => {
                let mut style = Style::default();
                // #809: literal colour where the rendition carried one (see `banner_lines`). A swept
                // cell takes the band's brightness instead, keeping its glyph — the light passes
                // over the word rather than replacing it.
                match lit {
                    Some(index) => style = style.fg(ratatui::style::Color::Indexed(index)),
                    None => {
                        if let Some(color) = cell.color(theme) {
                            style = style.fg(color);
                        }
                    }
                }
                if cell.attr.bold {
                    style = style.add_modifier(Modifier::BOLD);
                }
                if cell.attr.dim {
                    style = style.add_modifier(Modifier::DIM);
                }
                Span::styled(cell.glyph.to_string(), style)
            }
        }
    };
    // One art row: its cells (lit where the band crosses), then the bubble strip beside it. A row is
    // padded to the art's own width first, so the strip starts where the art ends and a row that is
    // short by accident cannot slide the bubbles left.
    let art_line = |y: usize, row: Vec<Option<crate::splash::Cell>>| -> Line<'static> {
        let mut spans: Vec<Span<'static>> = row
            .into_iter()
            .enumerate()
            .map(|(x, cell)| cell_span(cell, swept.get(&(x, y)).copied()))
            .collect();
        let mut used = row_len(&spans);
        if used < crate::splash::IRC_ART_WIDTH {
            spans.push(Span::raw(" ".repeat(crate::splash::IRC_ART_WIDTH - used)));
            used = crate::splash::IRC_ART_WIDTH;
        }
        // The bubbles in this row, left to right, each padded to its own column.
        let mut rising: Vec<(usize, char, u8)> = (crate::splash::IRC_ART_WIDTH
            ..crate::splash::IRC_ART_WIDTH + crate::splash::BUBBLE_COLUMNS)
            .filter_map(|x| bubbles.get(&(x, y)).map(|(g, c)| (x, *g, *c)))
            .collect();
        rising.sort_by_key(|(x, _, _)| *x);
        for (x, glyph, colour) in rising {
            if used < x {
                spans.push(Span::raw(" ".repeat(x - used)));
                used = x;
            }
            spans.push(Span::styled(
                glyph.to_string(),
                Style::default().fg(ratatui::style::Color::Indexed(colour)),
            ));
            used += 1;
        }
        Line::from(spans)
    };
    let art = crate::splash::irc_rows(rendition);
    if width < crate::splash::SIDE_BY_SIDE_MIN_WIDTH {
        // Not wide enough to sit beside the art: the facts go under it.
        let mut rows: Vec<Line<'static>> = art
            .into_iter()
            .enumerate()
            .map(|(y, row)| art_line(y, row))
            .collect();
        rows.push(Line::from(""));
        for line in info {
            rows.push(Line::from(Span::styled(clip(&line), dim)));
        }
        return rows;
    }
    // Room for both: the info column sits past the bubble strip and a gap, and the splash costs only
    // the art's own height. `indent` is the column the info starts at — far enough right that a
    // bubble never writes into it.
    let indent = crate::splash::IRC_ART_WIDTH
        + crate::splash::BUBBLE_COLUMNS
        + crate::splash::INFO_GAP as usize;
    let info_width = (width as usize).saturating_sub(indent);
    let mut rows: Vec<Line<'static>> = art
        .into_iter()
        .enumerate()
        .map(|(y, row)| {
            let mut line = art_line(y, row);
            let used = line.width();
            // The info starts on the art's first row and runs down it.
            if let Some(text) = info.get(y) {
                if used < indent {
                    line.spans.push(Span::raw(" ".repeat(indent - used)));
                }
                let text: String = text.chars().take(info_width).collect();
                line.spans.push(Span::styled(text, dim));
            }
            line
        })
        .collect();
    // #809: the wordmark is only FOUR rows while the info can be six (version, model, session, cwd,
    // the memory verdict, the `/help` hint), so the side-by-side column can be out of rows before it
    // is out of lines. The rest go BELOW the art on the same indent rather than being dropped — the
    // #798 verdict and the `/help` hint are the two that used to fall off.
    for text in info.iter().skip(crate::splash::IRC_ART_HEIGHT) {
        let pad = " ".repeat(indent);
        let text: String = text.chars().take(info_width).collect();
        rows.push(Line::from(vec![Span::raw(pad), Span::styled(text, dim)]));
    }
    rows
}

/// The drawn width of a span list, in cells. Used to pad a row out to a column without assuming
/// every span is one cell wide.
#[must_use]
fn row_len(spans: &[Span<'static>]) -> usize {
    spans.iter().map(|s| s.content.chars().count()).sum()
}

/// A pinned elapsed time in milliseconds, or `None` when a capture harness did not set
/// [`ELAPSED_ENV`]. The renderer's spinner frame is a pure function of this number
/// (`elapsed_ms / 120`), so pinning it makes a recorded status row reproducible; a malformed
/// value is ignored rather than drawn as `0`, because a step the harness did not ask for must
/// not silently become one.
#[must_use]
fn pinned_elapsed(pinned: Option<&str>) -> Option<u64> {
    pinned.and_then(|p| p.trim().parse::<u64>().ok())
}

/// #295 gap 5: the header suffix naming history the model is no longer shown. The oldest turns are
/// still on disk and still in the transcript pane, so the figure is stated as what it is — the
/// request folded them away, nothing was lost. `0` renders an empty string, which is what keeps an
/// unfolded session's header byte-identical.
#[must_use]
fn folded_history_label(older: usize) -> String {
    if older == 0 {
        return String::new();
    }
    // Observed wording: `10771 earlier messages — kept on disk, folded on the wire`. The em dash
    // separates the count from where the messages went, and both halves matter — "kept on disk"
    // says nothing was lost, "folded on the wire" says the model is not seeing it.
    format!(" \u{b7} {older} earlier messages \u{2014} kept on disk, folded on the wire")
}

/// #295 gap 2b: the dim detail drawn after one background-task row's label — the agent type when
/// one was named, the child's own last activity, its state, and how long it has been running.
///
/// Every field is optional in the event, so each half is appended only when it has something to
/// say: a row is never padded with an empty ` · ` placeholder.
fn row_detail(row: &crate::BackgroundTaskRow) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(kind) = row.agent_type.as_deref().filter(|k| !k.trim().is_empty()) {
        parts.push(kind.to_string());
    }
    let activity = row.activity.trim();
    if !activity.is_empty() {
        parts.push(activity.to_string());
    }
    if !row.status.is_empty() {
        parts.push(row.status.clone());
    }
    if let Some(secs) = row.elapsed_secs {
        parts.push(row_elapsed(secs));
    }
    if parts.is_empty() {
        return String::new();
    }
    format!(" \u{b7} {}", parts.join(" \u{b7} "))
}

/// A background row's age, in the same compact form the agent tree uses (`42s`, `3m12s`).
fn row_elapsed(secs: u64) -> String {
    let (hours, minutes, seconds) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if hours > 0 {
        format!("{hours}h{minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m{seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

/// The timestamp in Jack's header: `HH:MM:SSZ` in UTC, or `pinned` verbatim when a capture
/// harness set [`CLOCK_ENV`].
///
/// The live value is the wall clock, and a recorded grid that embeds it can never be reproduced —
/// two `--record` runs a second apart differ in one row, which is exactly what the two-capture
/// determinism arm checks. Pinning is therefore the *harness's* job (it knows it is recording),
/// not the renderer's: the operator's live screen keeps a real time, and the recorded one is a
/// constant. UTC rather than local time keeps the renderer free of a timezone dependency; the
/// `Z` suffix makes the zone explicit instead of silently implying the reader's.
/// #738: one notice row's text — `-!- text` under the `irc` theme, the long-standing `[note] text`
/// everywhere else, so every pinned frame built on that prefix stays valid unchanged.
fn note_text(irc: bool, text: &str) -> String {
    if irc {
        crate::irc::notice_line(text)
    } else {
        format!("[note] {text}")
    }
}

/// #738: the OS username, the `irc` theme's nick when `ui.nick` is unset. Resolved at launch by
/// the renderer's constructor; the renderer itself never reads the environment per frame, so a
/// pinned capture stays deterministic.
fn os_username() -> Option<String> {
    std::env::var("USER")
        .or_else(|_| std::env::var("LOGNAME"))
        .ok()
        .filter(|n| !n.trim().is_empty())
}

/// #354: the operator's home directory for the shell-form composer prompt, which shortens the
/// session cwd to `~`. Resolved once at construction, like [`os_username`], so the render path
/// itself never reads the environment and a pinned capture stays deterministic.
fn os_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// #354: the machine's hostname for the shell-form prompt (`user@host:~/path$ `). `HOSTNAME` wins
/// when a harness pins it; otherwise the kernel's own name; otherwise `localhost`, so the prompt is
/// still a prompt.
fn os_hostname() -> String {
    let from_env = std::env::var("HOSTNAME")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty());
    let from_kernel = || {
        std::fs::read_to_string("/proc/sys/kernel/hostname")
            .ok()
            .map(|h| h.trim().to_string())
            .filter(|h| !h.is_empty())
    };
    from_env
        .or_else(from_kernel)
        .unwrap_or_else(|| "localhost".to_string())
}

#[must_use]
fn header_clock(pinned: Option<&str>, zone: ClockZone) -> String {
    // #758: an EMPTY or whitespace-only pin means "not pinned", not "pin the clock to nothing".
    // A capture harness exports a real value; a test that must see the LIVE clock can then pass
    // `JACK_TUI_CLOCK=` to disarm one inherited from the job, the same way `NO_COLOR=` disarms an
    // inherited `NO_COLOR` beside it. Returning "" here would blank every header in the grid.
    if let Some(p) = pinned.filter(|p| !p.trim().is_empty()) {
        return p.to_string();
    }
    let secs = std::env::var(EPOCH_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or_else(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0)
        });
    clock_at(secs, zone, local_offset_secs)
}

/// Which zone the DISPLAY clock renders in (#758).
///
/// The operator saw every stamp two hours off: the clock was hard-coded UTC (`secs % 86400` plus a
/// `Z`), and their zone is EET. Data on disk — debug logs, transcripts — stays UTC; this governs
/// only what is drawn.
///
/// Local is the default because a terminal clock that disagrees with `date(1)` in the same window
/// reads as broken, and the operator should not have to discover a setting to fix it. UTC is the
/// opt-in (`ui.clock = "utc"`, or `JACK_TUI_CLOCK_ZONE=utc`) for anyone who wants it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ClockZone {
    /// The operator's own zone: `TZ`, else `/etc/localtime`. No `Z` suffix — it is not UTC.
    #[default]
    Local,
    /// UTC, with the trailing `Z` the stamp has always carried.
    Utc,
}

impl ClockZone {
    /// Parse a zone name, case- and whitespace-insensitively. `None` for an unknown name so a
    /// caller can distinguish "not set" from "set to nonsense" rather than silently choosing.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "local" => Some(Self::Local),
            "utc" => Some(Self::Utc),
            _ => None,
        }
    }

    /// Pick the zone from the process environment (`JACK_TUI_CLOCK_ZONE`).
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_vars(std::env::var(CLOCK_ZONE_ENV).ok())
    }

    /// The decision as a pure function, so it is testable without mutating the environment.
    ///
    /// An unset OR unrecognised value is [`ClockZone::Local`]: local is the documented default, and
    /// a mistyped setting must not silently fall back to the very thing the operator was avoiding.
    /// (The runner reports an unknown value by name; this stays total.)
    #[must_use]
    pub fn from_vars(value: Option<String>) -> Self {
        value
            .as_deref()
            .and_then(Self::from_name)
            .unwrap_or(Self::Local)
    }
}

/// `HH:MM:SS` for an epoch second count shifted by `offset` — pure, so the arithmetic is testable
/// without a timezone database or a clock. `rem_euclid` keeps a negative local offset (the Americas)
/// on the correct day rather than wrapping to the previous one.
fn hms(secs: i64) -> String {
    let day = secs.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", day / 3_600, (day / 60) % 60, day % 60)
}

/// The display clock for an epoch second count, in `zone` (#758).
///
/// `offset` is the LOCAL zone's offset at that instant, injected so the local arm is testable
/// without touching the process environment; the live caller passes [`local_offset_secs`].
#[must_use]
fn clock_at(secs: u64, zone: ClockZone, offset: fn(u64) -> Option<i64>) -> String {
    match zone {
        ClockZone::Utc => format!("{}Z", hms(secs as i64)),
        ClockZone::Local => {
            // A host with no readable zone database still has to draw SOMETHING. Falling back to
            // UTC keeps the clock truthful and merely un-suffixed, rather than blank.
            let shift = offset(secs).unwrap_or(0);
            hms(secs as i64 + shift)
        }
    }
}

/// The local zone's offset from UTC at `secs`, in seconds east (#758).
///
/// Only the C library knows this: `TZ` and `/etc/localtime` are its inputs, and the offset CHANGES
/// twice a year. Reading `TZ` by hand would be wrong for half the year, so `localtime_r` is asked
/// for the offset *at that instant* — which is exactly what DST requires.
///
/// `None` when the zone is unreadable, so the caller can degrade rather than draw a wrong hour.
fn local_offset_secs(secs: u64) -> Option<i64> {
    // SAFETY: `localtime_r` takes a pointer to an initialised `tm` it fills in, and writes nothing
    // outside it. Both arguments outlive the call, and the return value is checked for null before
    // `tm` is read -- so no uninitialised read and no dangling pointer.
    unsafe {
        let t = secs as libc::time_t;
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&t, &mut tm).is_null() {
            return None;
        }
        // An `as` cast plus a scoped allow: `tm_gmtoff` is already `i64` on a 64-bit target, where
        // Clippy calls the cast unnecessary, but it is narrower on a 32-bit one, where dropping the
        // cast would not compile. `i64::from` only moves the same complaint to `useless_conversion`.
        #[allow(clippy::unnecessary_cast)]
        Some(tm.tm_gmtoff as i64)
    }
}

/// Render assistant text as markdown (#189): **GFM pipe tables → aligned, bordered columns**, ATX
/// headings, `-`/`*` bullet and `1.` numbered list items, `>` block quotes, **fenced code blocks**
/// (``` … ```), and inline `**emphasis**` / `` `code` ``. Anything it does not recognise falls
/// through as plain text, so no content is ever dropped.
///
/// Clean-room: this renderer is Jack's own. The *shape* it targets — a table drawn as aligned
/// columns with borders — was established from an observed side-by-side run (the operator's),
/// never from source; the exact glyphs are Jack's choice.
///
/// Test-only since **T-29**: the renderer always goes through [`render_markdown_cached`] so an
/// in-flight message reuses its block cache; this wrapper exists so tests can render once without
/// carrying a cache.
///
/// `available` is the pane width the table must fit (#717); a test that does not care about
/// tables passes [`tool_render::ROW_WRAP`], the width a table was implicitly drawn at before.
#[cfg(test)]
fn render_markdown(text: &str, theme: &Theme) -> Vec<Line<'static>> {
    render_markdown_cached(
        text,
        theme,
        tool_render::ROW_WRAP,
        &mut MarkdownCache::default(),
    )
}

/// The cached renderer (**T-29**), with a caller-owned block cache. It keeps one
/// [`MarkdownCache`] across the re-renders of an in-flight message; a standalone call gets a
/// throwaway cache, so its output is unchanged.
///
/// `available` is the width the pane will draw at, and only a table consumes it (#717): a table is
/// aligned against its own cells, so it cannot be left to the transcript's line wrapper the way
/// prose is, and it has to know the width to fit itself. It is in the table's cache key, so a
/// RESIZE re-renders the block (a table cached at 160 and reused at 60 would keep overflowing) while
/// every non-table block — which the width cannot change — still hits.
/// #790: prepare one assistant/thought text block for layout.
///
/// Trailing whitespace-only rows are dropped (they are the message's terminator, not content) and
/// runs of blank rows INSIDE the block collapse to exactly one, so a paragraph break still reads as
/// a break while a triple newline no longer costs three rows. Line content is otherwise untouched —
/// in particular this must not `trim()` each line, or an indented block would lose its shape.
fn normalise_block_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blank_run = 0usize;
    for line in text.lines() {
        if line.trim().is_empty() {
            blank_run += 1;
            continue;
        }
        if !out.is_empty() {
            for _ in 0..blank_run.min(1) {
                out.push('\n');
            }
            out.push('\n');
        }
        blank_run = 0;
        out.push_str(line.trim_end());
    }
    out
}

fn render_markdown_cached(
    text: &str,
    theme: &Theme,
    available: usize,
    cache: &mut MarkdownCache,
) -> Vec<Line<'static>> {
    // #790: a text block's own trailing newlines are not layout. `str::lines()` yields the empty
    // line before a final terminator, so `"…\n\n"` rendered a gutter-only row at the foot of every
    // reply, and the block-end spacer (below) added a second one — two empty rows per message.
    // Normalising here rather than at the `AssistantTextDone` caller is what also covers the
    // STREAMING frame, because `clip_streaming_tail` keeps the trailing newline (#478): without
    // this the blank row would flicker in on every delta and vanish at commit.
    let text = &normalise_block_text(text);
    // T-28 (spec §6.1 `hasMarkdownSyntax`): a fast path that skips the block lexer and the inline
    // scanner entirely for plain text — no heading/list/quote/fence/table marker and no inline
    // `**`/`` ` ``/link. The output is byte-identical to the general path over `inline_spans`
    // (which, finding no marker, yields one raw span per line), so this is a pure speed-up of the
    // streaming re-render and changes nothing that renders. Plain text carries no colour, so the
    // path is theme-independent (T-30 only styles fenced code, which is a markdown marker).
    if !has_markdown_syntax(text) {
        return text
            .lines()
            .map(|line| {
                if line.trim().is_empty() {
                    Line::from("")
                } else {
                    Line::from(line.to_string())
                }
            })
            .collect();
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        // A fenced code block (#189): a ``` opener … a ``` (or EOF) closer. Checked BEFORE the
        // table rule, because a fence body may itself contain `|` rows. The fence markers are
        // dropped; the body is drawn indented (no frame glyph — #173) and, when the fence names a
        // language, **syntax-highlighted against the theme** (T-30, `fence_language`/`code_line`).
        if is_fence(lines[i]) {
            let lang = fence_language(lines[i]);
            let body_start = i + 1;
            i += 1; // the opening fence
            while i < lines.len() && !is_fence(lines[i]) {
                i += 1;
            }
            // T-29: the cache key is the whole block — kind, language, body — so an unchanged
            // fence is cloned out of the cache on the next streaming re-render.
            let body = lines[body_start..i].join("\n");
            let key = format!("fence\u{1f}{lang}\u{1f}{body}");
            let block = cache.get_or_render(key, || {
                lines[body_start..i]
                    .iter()
                    .map(|line| code_line(&lang, line, theme))
                    .collect()
            });
            out.extend(block);
            i += 1; // the closing fence, or one past EOF when unterminated
            continue;
        }
        // A GFM table: a `|`-row immediately followed by a delimiter row.
        if lines[i].trim_start().starts_with('|')
            && i + 1 < lines.len()
            && is_table_delimiter(lines[i + 1])
        {
            let header = i;
            i += 2; // header + delimiter row
            while i < lines.len() && lines[i].trim_start().starts_with('|') {
                i += 1;
            }
            // T-29: a table's rows are aligned **against each other**, so the block — not the row
            // — is the cache unit. #717: the width is part of the key too, or a table cached at
            // 160 columns would be replayed unchanged into a 60-column pane and overflow again.
            let source = lines[header..i].join("\n");
            let key = format!("table\u{1f}{available}\u{1f}{source}");
            let block = cache.get_or_render(key, || {
                let mut rows = vec![table_cells(lines[header])];
                for line in &lines[header + 2..i] {
                    rows.push(table_cells(line));
                }
                render_table(&rows, available, theme)
            });
            out.extend(block);
            continue;
        }
        // Any other line is its own block; the line's own text determines how it renders, so the
        // cached unit is the line.
        let line = lines[i];
        let key = format!("line\u{1f}{line}");
        let block = cache.get_or_render(key, || vec![render_markdown_line(line, theme)]);
        out.extend(block);
        i += 1;
    }
    out
}

/// Render one non-fence, non-table Markdown line: heading, blank, bullet, numbered item, block
/// quote, or prose. Deterministic from the line's own text, which is what lets **T-29** cache it
/// by that text alone.
fn render_markdown_line(line: &str, theme: &Theme) -> Line<'static> {
    if let Some(heading) = heading_text(line) {
        // §6.1: a heading is bold **and** underlined (both emphasis modifiers).
        Line::from(Span::styled(
            heading,
            Style::default().add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        ))
    } else if line.trim().is_empty() {
        Line::from("")
    } else if let Some(item) = list_item(line) {
        let mut spans = vec![Span::raw("\u{2022} ")];
        spans.extend(inline_spans(item, theme));
        Line::from(spans)
    } else if let Some((num, item)) = numbered_item(line) {
        // An ordered-list item keeps its own number (#189) — `1. first` — so the reader can
        // tell it apart from a bullet list. The number is drawn in place of the bullet glyph.
        let mut spans = vec![Span::raw(format!("{num}. "))];
        spans.extend(inline_spans(item, theme));
        Line::from(spans)
    } else if let Some(quote) = blockquote_text(line) {
        // A block quote (#189): a `│` lead-in per spec §6.1, dimmed. The `│` is Jack's own
        // choice of glyph; it is not a frame cell (it is content, one per row, not a border).
        let marker = Span::styled(
            "\u{2502} ",
            Style::default().fg(theme.resolve(Token::DimDetail)),
        );
        let mut spans = vec![marker];
        spans.extend(inline_spans(quote, theme));
        Line::from(spans)
    } else {
        Line::from(inline_spans(line, theme))
    }
}

/// Whether `text` carries any Markdown Jack's renderer would treat specially (spec §6.1
/// `hasMarkdownSyntax`) — a heading/list/quote/fence/table marker at a line start, or an inline
/// `**`/`` ` ``/link. When it does **not**, [`render_markdown_cached`] takes its plain-text fast path
/// (T-28) and skips the lexer; when it does, the general path runs. The check is deliberately
/// **over-inclusive** — a false *yes* only forgoes the fast path (the general path still renders
/// correctly), never a false *no* that would draw a marked line as literal prose. The block
/// predicates are the same ones the renderer matches with, so the two cannot drift.
fn has_markdown_syntax(text: &str) -> bool {
    // Inline markers: `**bold**`, `` `code` ``, `[label](url)`.
    if text.contains("**") || text.contains('`') || text.contains("](") {
        return true;
    }
    // Block markers, per line.
    text.lines().any(|line| {
        let t = line.trim_start();
        t.starts_with('#')
            || t.starts_with('|')
            || t.starts_with('>')
            || t.starts_with("- ")
            || t.starts_with("* ")
            || numbered_item(t).is_some()
    })
}

/// Clip the **in-flight** assistant text to its last complete line (T-18, spec §4.2/§13.4).
///
/// While a turn streams, the transcript's last logical line grows; ratatui word-wraps at draw time
/// (`Paragraph::wrap`, `Wrap { trim: false }`), so a word crossing the pane width makes the wrapped
/// tail jump — the re-wrap-mid-word jitter. Hide the partial final line (everything after the last
/// `\n`) so the visible tail ends on a line break. A message with **no** interior newline yet — a
/// single in-progress first line — is returned whole: there is no complete line to clip against, and
/// hiding it entirely would blank a short reply (the #229 streaming case). The committed transcript
/// is unaffected: on `AssistantTextDone` the whole buffer is drawn by `render_assistant(false)`.
fn clip_streaming_tail(text: &str) -> &str {
    match text.rfind('\n') {
        // Include the newline so `render_markdown`'s `lines()` sees the line as complete.
        Some(nl) => &text[..=nl],
        None => text,
    }
}

/// Render one thinking block (**T-24**): dimmed, indented, one row per physical line — or a single
/// summary row when collapsed. Reasoning is deliberately **not** markdown-rendered: it is context,
/// not an answer, and tokenising it would let a stray ``` or `|` restyle the transcript.
/// Stamp the keyboard focus marker on a collapsible block's row (#358): the row's own bullet is
/// swapped for [`FOCUS_GLYPH`] and the line is bolded. The bullet is one cell in every form
/// (`»`, `▸`, `⋯`), so this never changes a row's width or wrapped height.
fn mark_focus_row(mut line: Line<'static>) -> Line<'static> {
    // The marker replaces the row's OWN lead glyph, whatever form the block took: a run summary or
    // a reasoning line (`▸`), an expanded reasoning line (`⋯`), a shaped call (`»`), a shell-style
    // call (`$`), the speaker's `●`, or an already-focused row (`▶`). Matching only the first
    // non-space character is what keeps a `$` inside a Bash command from being mistaken for the
    // lead — the bug that made a focused single-call row look unfocused.
    let mut lead = None;
    'search: for (index, span) in line.spans.iter().enumerate() {
        for (i, c) in span.content.char_indices() {
            if c == ' ' {
                continue;
            }
            if matches!(
                c,
                '\u{00bb}' | '\u{25b8}' | '\u{22ef}' | '\u{25b6}' | '\u{25cf}' | '$'
            ) {
                lead = Some((index, i, c.len_utf8()));
            }
            break 'search;
        }
    }
    if let Some((index, i, len)) = lead {
        let span = &mut line.spans[index];
        let mut text = String::with_capacity(span.content.len());
        text.push_str(&span.content[..i]);
        text.push(FOCUS_GLYPH);
        text.push_str(&span.content[i + len..]);
        span.content = text.into();
    }
    line.style = line.style.add_modifier(Modifier::BOLD);
    line
}

/// A [`Tone`]'s palette entry — the one mapping every tool/run row goes through (#358 lifted it
/// out of `card_finish` so the run builders can style their own rows).
fn tone_style(tone: Tone, theme: &Theme) -> Style {
    Style::default().fg(theme.resolve(match tone {
        Tone::Plain => Token::StatusText,
        Tone::Dim => Token::DimDetail,
        Tone::Success => Token::Success,
        Tone::Warning => Token::Warning,
        Tone::Error => Token::Error,
        Tone::Accent => Token::SpeakerJack,
    }))
}

/// The committed thinking blocks that cover `gap` **exactly**, in arrival order (#358).
///
/// A new call joins the previous run across reasoning, but only across reasoning: `None` means some
/// row in the gap — prose, a notice, an error preview, or part of a block that starts above the gap
/// — is not a thought, so adjacency ends and a new run starts. An empty gap is `Some(vec![])`, which
/// is the ordinary adjacent-call case.
fn thinking_covering(blocks: &[ThinkingBlock], gap: std::ops::Range<usize>) -> Option<Vec<usize>> {
    let mut indices = Vec::new();
    let mut at = gap.start;
    for (i, block) in blocks.iter().enumerate() {
        if at >= gap.end {
            break;
        }
        let end = block.start + block.len;
        if end <= at {
            continue; // entirely above the gap
        }
        if block.start > at {
            return None; // a row the blocks do not cover
        }
        at = end;
        indices.push(i);
    }
    (at >= gap.end).then_some(indices)
}

/// The **collapsed** rows of a tool run (#358): a single summary row, plus the first error lines
/// of every failed member — the #336 rule that a failure explains itself without expanding — and,
/// under those lines, the row naming how much of the failure's output they still hide (#360).
fn run_collapsed(members: &[ToolMember], theme: &Theme) -> Vec<Line<'static>> {
    let summary = if members.len() == 1 {
        members[0].header.clone()
    } else {
        let digests: Vec<(String, Duration, bool)> = members
            .iter()
            .map(|m| (m.name.clone(), m.elapsed, m.failed))
            .collect();
        let (text, tone) = tool_render::run_summary(&digests);
        Line::from(Span::styled(text, tone_style(tone, theme)))
    };
    let mut out = vec![summary];
    for member in members.iter().filter(|m| m.failed) {
        out.extend(member.error_preview.iter().cloned());
        // #360: the failed block names what its preview still hides, directly under the preview
        // and above the next row — the count belongs to the truncation, not to the call row.
        out.extend(member.remainder.iter().cloned());
    }
    out
}

/// The **inline** expansion of a run (#358): the summary row and at most [`INLINE_CAP`] result
/// rows, then a `… +M lines` remainder row. Enough to read a diff hunk or a file head; the rest
/// stays one `ctrl+g` away and never buries the conversation.
fn run_inline(members: &[ToolMember], theme: &Theme) -> Vec<Line<'static>> {
    let mut out = run_collapsed(members, theme);
    let head = out.len();
    let mut hidden = 0usize;
    for member in members {
        // Absorbed reasoning comes back first: the call it preceded, in arrival order (#358).
        // The block was sealed to a one-line `▸ thought` pill while the run was collapsed;
        // expanding the run is what lifts that, so the reasoning is drawn as text (#358). It is
        // drawn unconditionally because absorption REMOVES the block from `thinking_blocks` — a
        // pill here would have no `BlockRef` to toggle and its text would be unreachable.
        for block in &member.pre {
            for row in thinking_lines(&block.text, false, theme, block.elapsed) {
                if out.len() - head < INLINE_CAP {
                    out.push(row);
                } else {
                    hidden += 1;
                }
            }
        }
        // A failure's preview is already bounded (#336), so it is drawn as committed.
        for row in &member.error_preview {
            if out.len() - head < INLINE_CAP {
                out.push(row.clone());
            } else {
                hidden += 1;
            }
        }
        // #295/U6: an expanded result row is FOLDED here, not at construction, because this is the
        // only view that draws a successful body. A single-line JSON blob used to reach the pane as
        // one row and wrap at column 0 under `Wrap { trim: false }`, reading as another answer line
        // (the U6 defect); a very long one swallowed the pane. [`tool_render::visual_rows`] keeps
        // the dispatcher prefix on the first row, indents every fold under the `↳` detail, and past
        // the show budget truncates with a `… +N chars` tail. A row inside the budget comes back
        // byte-identical, so short shapes are unchanged.
        //
        // Deliberately NOT at construction: `member.body` also feeds `run_full`, whose `ctrl+o`
        // view promises every result row uncapped — folding the stored rows would truncate the one
        // view that exists to show everything.
        for row in &member.body {
            // A body row is built as one styled span, so the fold takes its text and carries its
            // own style over: `Line::from(Span::styled(..))` leaves `Line::style` at the default,
            // so reading `row.style` here would silently drop the tone.
            let text: String = row.spans.iter().map(|s| s.content.to_string()).collect();
            let tone = row.spans.first().map(|s| s.style).unwrap_or_default();
            for folded in tool_render::visual_rows(&text) {
                if out.len() - head < INLINE_CAP {
                    out.push(Line::from(Span::styled(folded, tone)));
                } else {
                    hidden += 1;
                }
            }
        }
    }
    if hidden > 0 {
        out.push(Line::from(Span::styled(
            format!("  \u{2026} +{hidden} lines"),
            tone_style(Tone::Dim, theme),
        )));
    }
    out
}

/// The **full** detail of a run (#358): every member's header and every result row. The `ctrl+o`
/// transcript view splices this in, so that view is never capped.
fn run_full(members: &[ToolMember], theme: &Theme) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for member in members {
        for block in &member.pre {
            // Same rule as the inline view: an expanded run shows the reasoning, not its pill
            // (an absorbed block is not in `thinking_blocks`, so no toggle could lift it).
            out.extend(thinking_lines(&block.text, false, theme, block.elapsed));
        }
        out.push(member.header.clone());
        out.extend(member.body.iter().cloned());
    }
    out
}

fn thinking_lines(
    text: &str,
    collapsed: bool,
    theme: &Theme,
    elapsed: Option<Duration>,
) -> Vec<Line<'static>> {
    let style = Style::default().fg(theme.resolve(Token::DimDetail));
    if collapsed {
        // #358: one dim line, not a row per `⋯`. The duration is what the operator asked for
        // (`▸ thought 42s`); the line count it replaced is no longer interesting, and the whole
        // block is one click or `tab`+`enter` away.
        // #295 span form: a long reasoning block says `2m03s`, not `123s` — the same span the
        // status row and the tool cards beside it draw. Sub-minute pills keep the `42s` shape.
        let span = crate::status::fmt_span(elapsed.map_or(0.0, |e| e.as_secs_f64()), 0);
        return vec![Line::from(Span::styled(
            format!("  {THINK_GLYPH} thought {span}"),
            style,
        ))];
    }
    // #790: same rule as a reply — a trailing newline must not leave a bare `⋯` row, and a
    // paragraph break inside the block keeps exactly one.
    normalise_block_text(text)
        .lines()
        .flat_map(|line| {
            let row = format!("{THINKING_PREFIX}{line}");
            tool_render::thought_rows(&row, THINKING_CONT)
                .into_iter()
                .map(|folded| Line::from(Span::styled(folded, style)))
        })
        .collect()
}

/// The text of an ATX heading (`## Title` → `Title`), or `None` if `line` is not a heading.
fn heading_text(line: &str) -> Option<String> {
    let t = line.trim_start();
    let hashes = t.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && t[hashes..].starts_with(' ') {
        Some(t[hashes..].trim().to_string())
    } else {
        None
    }
}

/// The body of a `-`/`*` list item, or `None`.
fn list_item(line: &str) -> Option<&str> {
    let t = line.trim_start();
    t.strip_prefix("- ").or_else(|| t.strip_prefix("* "))
}

/// Whether `line` opens or closes a fenced code block — a run of ``` at the start of the trimmed
/// line (``` or ```rust). A `~~~` fence is not recognised; GFM allows both but Jack renders ```` only.
fn is_fence(line: &str) -> bool {
    line.trim_start().starts_with("```")
}

/// The info word after a fenced block's opening ``` (`"```rust"` → `"rust"`), lower-cased, or the
/// empty string for a bare fence. Only the first word is used (```` ```rust,ignore ```` → `rust`).
fn fence_language(line: &str) -> String {
    line.trim_start()
        .trim_start_matches('`')
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// One body line of a fenced code block (**T-30**): the indent, then the line split into
/// [`crate::highlight::Kind`] runs, each mapped to a theme token (`theme.resolve`). A fence with
/// **no** language keeps the pre-T-30 rendering — the whole body, indented, in one plain colour —
/// since there is no info word to key the highlighter off.
fn code_line(lang: &str, line: &str, theme: &Theme) -> Line<'static> {
    if lang.is_empty() {
        let body = format!("{CODE_INDENT}{line}");
        return Line::from(Span::styled(
            body,
            Style::default().fg(theme.resolve(Token::StatusText)),
        ));
    }
    let mut spans: Vec<Span<'static>> = vec![Span::raw(CODE_INDENT.to_string())];
    for (kind, text) in crate::highlight::tokens(lang, line) {
        let style = match kind {
            Kind::Comment => Style::default().fg(theme.resolve(Token::CodeComment)),
            Kind::String => Style::default().fg(theme.resolve(Token::CodeString)),
            Kind::Keyword => Style::default().fg(theme.resolve(Token::CodeKeyword)),
            Kind::Number => Style::default().fg(theme.resolve(Token::CodeNumber)),
            // Ordinary code keeps the one plain colour the fence body used before T-30.
            Kind::Default => Style::default().fg(theme.resolve(Token::StatusText)),
        };
        spans.push(Span::styled(text.to_string(), style));
    }
    Line::from(spans)
}

/// A numbered-list item: its number and body (`"3. do it"` → `("3", "do it")`). Requires a `.`
/// followed by a space, so a sentence that merely begins with a number is left as prose.
fn numbered_item(line: &str) -> Option<(&str, &str)> {
    let t = line.trim_start();
    let digits = t.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return None;
    }
    let rest = t.get(digits..)?;
    let item = rest.strip_prefix(". ")?;
    Some((&t[..digits], item))
}

/// The body of a block quote (`"> quoted"` → `"quoted"`), or `None`. A bare `>` (empty quote) yields
/// an empty body, which is a legitimate blank quote row.
fn blockquote_text(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let rest = t.strip_prefix('>')?;
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

/// Whether `line` is a GFM table delimiter row (`|---|:--:|`).
fn is_table_delimiter(line: &str) -> bool {
    if !line.trim_start().starts_with('|') {
        return false;
    }
    let cells = table_cells(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim();
            !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')
        })
}

/// Split a table row into trimmed cells (`| a | b |` → `["a", "b"]`).
fn table_cells(line: &str) -> Vec<String> {
    line.trim()
        .trim_matches('|')
        .split('|')
        .map(|c| c.trim().to_string())
        .collect()
}

/// The narrowest a column's TEXT is ever squeezed, in display columns.
///
/// Below about this a column holds one or two characters per screen row and the grid stops being
/// easier to read than a list, which is what the stacked fallback is for.
const MIN_COL: usize = 4;

/// The display width of a span run: what the cells actually OCCUPY. A wide character (an em dash,
/// a CJK glyph) is two columns and the box glyphs are one, where `chars().count()` counted both
/// as one — the misalignment the operator saw.
fn spans_width(spans: &[Span<'static>]) -> usize {
    spans.iter().map(Span::width).sum()
}

/// The display width of one character, measured the way [`Span::width`] measures a span so a cell's
/// fold and its measurement cannot disagree about an em dash. ASCII is the common case and cannot
/// be wide, so it skips the allocation.
fn char_width(ch: char) -> usize {
    if ch.is_ascii() {
        1
    } else {
        Span::raw(ch.to_string()).width()
    }
}

/// Fold one cell's spans to `width` **display columns**, so a cell too long for its column wraps
/// inside it while the bars stay flat.
///
/// [`fold_answer_spans`] breaks by `char` count, which is right for a prose row (the paragraphs are
/// then folded again by the same measure) but wrong for a table cell: the column was measured in
/// display columns, so an em dash counted as one would be given one column and drawn in two, and
/// the row would push its right-hand bar out of line. This folds on the measure the column was
/// computed from. It keeps the same word-boundary preference, so a cell still breaks between words
/// where one is available; a single character wider than the whole column gets a row of its own
/// rather than being sliced.
fn fold_cell_spans(spans: &[Span<'static>], width: usize) -> Vec<Vec<Span<'static>>> {
    let mut chars: Vec<(char, Style)> = Vec::new();
    for span in spans {
        chars.extend(span.content.chars().map(|ch| (ch, span.style)));
    }
    let width = width.max(1);
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();
    let mut start = 0usize;
    loop {
        // How far the row can run from `start` before it reaches the column edge.
        let mut used = 0usize;
        let mut fit = start;
        while fit < chars.len() && used + char_width(chars[fit].0) <= width {
            used += char_width(chars[fit].0);
            fit += 1;
        }
        if fit >= chars.len() {
            rows.push(styled_run(&chars[start..]));
            break;
        }
        // Overflows: break at the last whitespace at or before the edge (the whitespace run is
        // consumed, as in prose), else hard-break at the edge. `fit == start` means even one
        // character is wider than the column, so it takes a row alone rather than looping.
        match (start..fit.max(start + 1))
            .rev()
            .find(|&i| chars[i].0.is_whitespace())
        {
            Some(i) => {
                rows.push(styled_run(&chars[start..i]));
                let mut next = i;
                while next < chars.len() && chars[next].0.is_whitespace() {
                    next += 1;
                }
                start = next;
            }
            None => {
                let end = if fit > start { fit } else { start + 1 };
                rows.push(styled_run(&chars[start..end]));
                start = end;
            }
        }
        if start >= chars.len() {
            break;
        }
    }
    rows
}

/// Draw table `rows` (header first) as aligned, bordered columns that FIT `available` columns.
///
/// The table used to be as wide as its longest cell whatever the pane, so any long cell pushed the
/// borders past the edge and the transcript's own wrapper then folded them onto several rows —
/// bars under bars, cell text spilling across the gaps, the third header landing under the first.
/// A table is aligned *internally*, so nothing but this function can fold it without destroying
/// that alignment; it therefore does the fitting itself:
///
/// * columns are measured on the **rendered** cell (inline markdown applied) in **display**
///   columns, so `**bold**` is measured as `bold` and an em dash as two cells;
/// * a table wider than the pane shrinks its columns **proportionally**, never below [`MIN_COL`],
///   and the leftover cells go back to the columns that still want them;
/// * a cell too wide for its column is **wrapped inside that column**, so one table row becomes
///   several screen rows and every one of them repeats the bars level with its neighbours;
/// * a pane too narrow to give every column even [`MIN_COL`] falls back to the stacked
///   `Header: value` form — a grid two characters wide is not worth preserving.
fn render_table(rows: &[Vec<String>], available: usize, theme: &Theme) -> Vec<Line<'static>> {
    if rows.is_empty() {
        return Vec::new();
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return Vec::new();
    }
    // Each column spends a border cell on its left, the closing border spends one more, and every
    // cell is padded by one space on each side. What survives is the room the text may occupy.
    let overhead = cols.saturating_mul(3).saturating_add(1);
    let Some(budget) = available.checked_sub(overhead) else {
        return render_table_stacked(rows, available, theme);
    };
    if budget < cols.saturating_mul(MIN_COL) {
        return render_table_stacked(rows, available, theme);
    }
    // Render every cell once, up front: the same spans are measured here and drawn below, so a
    // cell cannot be measured as one thing and painted as another.
    let rendered: Vec<Vec<Vec<Span<'static>>>> = rows
        .iter()
        .map(|row| {
            (0..cols)
                .map(|c| {
                    row.get(c)
                        .map(|text| inline_spans(text, theme))
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect();
    let mut widths = vec![0usize; cols];
    for row in &rendered {
        for (c, cell) in row.iter().enumerate() {
            widths[c] = widths[c].max(spans_width(cell));
        }
    }
    if widths.iter().sum::<usize>() > budget {
        widths = fit_widths(&widths, budget);
    }
    let mut out = Vec::new();
    out.push(Line::from(table_rule(
        &widths, '\u{250c}', '\u{252c}', '\u{2510}',
    )));
    for (ri, row) in rendered.iter().enumerate() {
        // Wrap each cell inside its OWN column: a row may become several screen rows, and each of
        // them repeats every bar, so the columns stay under each other however tall a cell gets.
        let wrapped: Vec<Vec<Vec<Span<'static>>>> = row
            .iter()
            .zip(&widths)
            .map(|(cell, w)| fold_cell_spans(cell, *w))
            .collect();
        let height = wrapped.iter().map(Vec::len).max().unwrap_or(1).max(1);
        for line in 0..height {
            let mut spans = vec![Span::raw("\u{2502}")];
            for (c, w) in widths.iter().enumerate() {
                let empty: Vec<Span<'static>> = Vec::new();
                let cell = wrapped
                    .get(c)
                    .and_then(|lines| lines.get(line))
                    .unwrap_or(&empty);
                spans.push(Span::raw(" "));
                spans.extend(cell.iter().cloned());
                spans.push(Span::raw(
                    " ".repeat((w + 1).saturating_sub(spans_width(cell))),
                ));
                spans.push(Span::raw("\u{2502}"));
            }
            out.push(Line::from(spans));
        }
        if ri == 0 {
            out.push(Line::from(table_rule(
                &widths, '\u{251c}', '\u{253c}', '\u{2524}',
            )));
        }
    }
    out.push(Line::from(table_rule(
        &widths, '\u{2514}', '\u{2534}', '\u{2518}',
    )));
    out
}

/// Shrink `natural` until it sums to at most `budget`, proportionally and never past [`MIN_COL`].
///
/// The caller has already established that `natural.len() * MIN_COL <= budget`, so an allocation
/// exists; this finds one that is fair (every column gives up roughly the same proportion) rather
/// than starving whichever column happened to be measured first. The proportional pass floors, so
/// the leftover cells are then handed back widest-first — a grid that stopped a few cells short of
/// the pane would waste exactly the room it was trying to use. The clamp UP to [`MIN_COL`] is what
/// makes a final trim necessary: with very skewed widths (`[100, 1]`) the narrow column is raised
/// above its share and the sum can land back OVER the budget, so anything still over is taken from
/// the widest columns again, down to the floor.
fn fit_widths(natural: &[usize], budget: usize) -> Vec<usize> {
    let total: usize = natural.iter().sum();
    let mut out: Vec<usize> = natural
        .iter()
        .map(|n| n.saturating_mul(budget).checked_div(total).unwrap_or(0))
        .collect();
    for (w, n) in out.iter_mut().zip(natural) {
        // A column narrower than the minimum cannot be clamped INTO that range, so the ceiling is
        // widened to the floor rather than left inverted.
        *w = (*w).clamp(MIN_COL, (*n).max(MIN_COL));
    }
    // The clamp may have overshot; give the excess back from the widest columns, never below the
    // floor (the caller guaranteed `len() * MIN_COL <= budget`, so this always terminates).
    let mut used: usize = out.iter().sum();
    while used > budget {
        let Some(i) = (0..out.len())
            .filter(|&i| out[i] > MIN_COL)
            .max_by_key(|&i| out[i])
        else {
            break;
        };
        out[i] -= 1;
        used -= 1;
    }
    let mut used: usize = out.iter().sum();
    while used < budget {
        let mut best: Option<usize> = None;
        for (i, (w, n)) in out.iter().zip(natural).enumerate() {
            if w < n && best.is_none_or(|b| out[b] < *w) {
                best = Some(i);
            }
        }
        match best {
            Some(i) => {
                out[i] += 1;
                used += 1;
            }
            // Every column is at its natural width already: the table simply does not need the
            // whole pane.
            None => break,
        }
    }
    out
}

/// The fallback for a pane that cannot hold a grid: one `Header: value` block per body row.
///
/// This is the shape that still reads when a table has more columns than the width can serve — the
/// data and its header stay together, wrapped like any other prose, instead of a grid squeezed to
/// slivers.
fn render_table_stacked(
    rows: &[Vec<String>],
    available: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let width = available.max(MIN_COL);
    let Some((headers, body)) = rows.split_first() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    // A header-only table has no body to attach to, so the headers stand alone as a list.
    if body.is_empty() {
        for cell in headers {
            out.extend(stacked_lines(None, cell, width, theme));
        }
        return out;
    }
    for row in body {
        if !out.is_empty() {
            out.push(Line::from(""));
        }
        for (c, cell) in row.iter().enumerate() {
            out.extend(stacked_lines(headers.get(c), cell, width, theme));
        }
    }
    out
}

/// One `Header: value` pair, wrapped at `width` display columns.
fn stacked_lines(
    header: Option<&String>,
    cell: &str,
    width: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    // The header is rendered inline like the rest of the cell text, so `**bold**` in a header is
    // styled here exactly as it is in the grid.
    if let Some(header) = header.filter(|h| !h.trim().is_empty()) {
        spans.extend(inline_spans(header, theme));
        spans.push(Span::raw(": "));
    }
    spans.extend(inline_spans(cell, theme));
    fold_cell_spans(&spans, width)
        .into_iter()
        .map(Line::from)
        .collect()
}

/// A horizontal table rule spanning `widths` (each column padded by the cell's two side spaces).
fn table_rule(widths: &[usize], left: char, mid: char, right: char) -> String {
    let mut s = String::new();
    s.push(left);
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            s.push(mid);
        }
        for _ in 0..(w + 2) {
            s.push('\u{2500}');
        }
    }
    s.push(right);
    s
}

/// Fold one markdown answer row into the physical rows the transcript draws (#295/U8, #584).
///
/// A reply row is folded at `budget` — [`tool_render::ROW_WRAP`] or the pane's content width if
/// that is narrower (see [`TuiUi::answer_fold_budget`]) — so an answer and a tool block break at the
/// same column and the transcript still reads as one grid, while a narrow pane still gets a break
/// that fits INSIDE it. Every row this returns is handed back to the caller, which prefixes the
/// answer's own gutter to each one — so a continuation hangs *under* the gutter instead of
/// restarting at column 0, where it would read as another actor's row.
///
/// **It breaks at a word boundary wherever there is one** (#584). The pre-#584 fold cut cleanly at
/// the budget, so a row could end `infere` / `returne` / `fro` and the operator reported the result
/// as hard to read. Now the fold scans back from the budget for the last run of whitespace and ends
/// the row there; the next row opens past that run, so no continuation starts on the space the break
/// landed on. Only a token that is longer than the whole budget on its own has no boundary to break
/// at, and that one is hard-split at the budget — a machine token has no words to respect, and the
/// copy path must be able to put it back together ([`FoldKind::Hard`]).
///
/// Each row therefore carries the [`FoldKind`] of the break that produced it, which the copy path
/// reads: a whitespace break must restore exactly one space, a hard break must restore nothing. Get
/// that wrong and a drag-select silently welds `column zero.` onto `ing`.
///
/// Three behaviours are preserved from #295/U8 because the shape depends on them:
///
/// * **The first row keeps its own leading indent**; a continuation never does. That is what
///   `trim_start_matches(' ')` bought and what the "next row opens past the whitespace run" rule
///   reproduces.
/// * **A blank paragraph yields one gutter-only row.** The renderer draws a paragraph break as a
///   bar with no text, so an empty reply row must still come back as one (empty) row rather than
///   vanishing.
/// * **It never truncates.** A tool result may be cut short (its detail is re-derivable from the
///   tool), but the model's own answer is the thing the user is here to read, so a long row folds
///   and stays whole. This is the same contract [`tool_render::thought_rows`] holds for reasoning.
///
/// One departure from [`tool_render::visual_rows`] is unchanged: it **still re-emits style runs**.
/// A markdown row is *several* styled spans — `**bold**`, `` `code` `` and a link each carry their
/// own style — so the piece given back for a row keeps the style of the span each character came
/// from. But the break POINT is now decided on one flattened `(char, style)` stream rather than
/// per-span, which is what makes it style-independent: with a per-span scan, `**bold**word` has no
/// whitespace inside either span, and a break could land differently depending on where the
/// renderer happened to put a span boundary — a break that moves when a word is emboldened is not a
/// word break at all.
fn fold_answer_spans(
    spans: &[Span<'static>],
    budget: usize,
) -> Vec<(Vec<Span<'static>>, FoldKind)> {
    // Flatten to one stream of (char, style) so the break search cannot depend on span boundaries.
    // Whitespace is `char::is_whitespace`, so a tab or a non-breaking space is a break candidate
    // exactly as a space is; the copy restores one plain space either way, which is what the
    // operator saw the break consume.
    let mut chars: Vec<(char, Style)> = Vec::new();
    for span in spans {
        chars.extend(span.content.chars().map(|ch| (ch, span.style)));
    }
    let budget = budget.max(1);
    let mut rows: Vec<(Vec<Span<'static>>, FoldKind)> = Vec::new();
    let mut start = 0usize;
    // `kind` is the break that OPENED the row at `start`: `Line` for the row the renderer was
    // handed, then whatever the previous row's break was.
    let mut kind = FoldKind::Line;
    loop {
        // `start` is the first char of this row's content. A row whose remaining content fits is
        // the row's own last piece: emit it and stop. An EMPTY tail is only emitted when it is the
        // whole row — a reply row that broke exactly at its last word has nothing to put after the
        // gutter, and drawing a bare bar there would add a row for a break that draws nothing. That
        // is the pre-#584 `!row.is_empty() || rows.is_empty()` rule, kept because a blank paragraph
        // still depends on its first half.
        let remaining = chars.len() - start;
        if remaining <= budget {
            if remaining > 0 || rows.is_empty() {
                rows.push((styled_run(&chars[start..]), kind));
            }
            break;
        }
        let limit = start + budget;
        // The last whitespace at or before the budget. `>` not `>=`, so the whitespace stays on
        // THIS row: the break consumes it and the punctuation of the word it followed stays with
        // the word on the row the operator reads it on.
        let break_at = (start..limit).rev().find(|&i| chars[i].0.is_whitespace());
        match break_at {
            // Break at a word boundary. The whitespace run itself is consumed — including any
            // run of spaces that extends past the budget — so the next row opens on content. If
            // everything after the run is empty the tail loop pushes a row with nothing after
            // the gutter, which is the blank-paragraph behaviour `Line` rows also rely on.
            Some(i) => {
                rows.push((styled_run(&chars[start..i]), kind));
                let mut next = i;
                while next < chars.len() && chars[next].0.is_whitespace() {
                    next += 1;
                }
                start = next;
                kind = FoldKind::Word;
            }
            // No boundary in the whole budget: one over-long token. Hard-split at exactly the
            // budget, restoring nothing on the copy side — a token with no word boundary inside
            // it must come back unbroken, which is what keeps a 179-char machine token one line
            // through OSC 52 (#343, `gate63`).
            None => {
                rows.push((styled_run(&chars[start..limit]), kind));
                start = limit;
                kind = FoldKind::Hard;
            }
        }
    }
    rows
}

/// Merge one row's `(char, style)` slice into [`Span`]s, one per maximal run of a single style, so
/// a fold that cuts through `**bold**` or `` `code` `` gives each piece its own style back instead
/// of recolouring the row. A run is contiguous when the styles compare equal, which is exactly the
/// granularity [`fold_answer_spans`] flattened them at.
fn styled_run(chars: &[(char, Style)]) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut run = String::new();
    let mut run_style: Option<Style> = None;
    for &(ch, style) in chars {
        if run_style != Some(style) {
            if let Some(s) = run_style {
                spans.push(Span::styled(std::mem::take(&mut run), s));
            }
            run_style = Some(style);
        }
        run.push(ch);
    }
    if let Some(s) = run_style {
        spans.push(Span::styled(run, s));
    }
    spans
}

/// Split `text` into styled spans, recognising `**bold**` and `` `code` `` (no nesting). An
/// unterminated marker is emitted literally rather than swallowing the rest of the line.
fn inline_spans(text: &str, theme: &Theme) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut rest = text;
    // The next inline construct, whichever comes first: `**bold**`, `` `code` ``, or
    // `[text](url)`. A `[` that does not open a well-formed link is treated as literal text.
    while let Some(idx) = [rest.find("**"), rest.find('`'), rest.find('[')]
        .into_iter()
        .flatten()
        .min()
    {
        if idx > 0 {
            spans.push(Span::raw(rest[..idx].to_string()));
        }
        if rest[idx..].starts_with("**") {
            if let Some(end) = rest[idx + 2..].find("**") {
                let bold = &rest[idx + 2..idx + 2 + end];
                spans.push(Span::styled(
                    bold.to_string(),
                    Style::default().add_modifier(Modifier::BOLD),
                ));
                rest = &rest[idx + 2 + end + 2..];
            } else {
                spans.push(Span::raw("**".to_string()));
                rest = &rest[idx + 2..];
            }
        } else if rest[idx..].starts_with('`') {
            if let Some(end) = rest[idx + 1..].find('`') {
                let code = &rest[idx + 1..idx + 1 + end];
                spans.push(Span::styled(
                    code.to_string(),
                    Style::default().fg(theme.resolve(Token::CodeKeyword)),
                ));
                rest = &rest[idx + 1 + end + 1..];
            } else {
                spans.push(Span::raw("`".to_string()));
                rest = &rest[idx + 1..];
            }
        } else if let Some((label, url, consumed)) = parse_link(&rest[idx..]) {
            // A link renders as its (underlined) text; when the target differs from the text, the
            // URL is appended dim in parentheses so the transcript keeps where it points — a
            // terminal cannot click. §6.1 names "links", not the presentation (Jack-design).
            spans.push(Span::styled(
                label.to_string(),
                Style::default().add_modifier(Modifier::UNDERLINED),
            ));
            if url != label {
                spans.push(Span::styled(
                    format!(" ({url})"),
                    Style::default().fg(theme.resolve(Token::Hint)),
                ));
            }
            rest = &rest[idx + consumed..];
        } else {
            spans.push(Span::raw("[".to_string()));
            rest = &rest[idx + 1..];
        }
    }
    if !rest.is_empty() {
        spans.push(Span::raw(rest.to_string()));
    }
    if spans.is_empty() {
        spans.push(Span::raw(String::new()));
    }
    spans
}

/// Parse a Markdown inline link at the **start** of `s` (`[label](url)`) → `(label, url,
/// bytes_consumed)`, or `None` if `s` does not begin with a well-formed link. `label` and `url` may
/// be empty; a `]` must be immediately followed by `(`, so `[a] and (b)` is not a link.
fn parse_link(s: &str) -> Option<(&str, &str, usize)> {
    let s = s.strip_prefix('[')?;
    let label_end = s.find(']')?;
    let label = &s[..label_end];
    let after_label = s[label_end + 1..].strip_prefix('(')?;
    let url_end = after_label.find(')')?;
    let url = &after_label[..url_end];
    // 1 (`[`) + label_end + 1 (`]`) + 1 (`(`) + url_end + 1 (`)`).
    let consumed = label_end + url_end + 4;
    Some((label, url, consumed))
}

#[async_trait]
impl<B: Backend + Send> Ui for TuiUi<B> {
    // #770: the resumed-session hooks. They forward to the inherent pair above so the runner can
    // reach them through `&U: Ui` — the resume path is generic over the renderer and has no
    // `TuiUi` to name. `HeadlessUi` takes the trait's no-op default: `-p` never draws a splash.
    fn begin_replay(&self) {
        Self::begin_replay(self);
    }

    fn end_replay(&self) {
        Self::end_replay(self);
    }

    async fn emit(&self, event: UiEvent) {
        // #478: a streamed delta is one of hundreds a second, and each one used to paint a full
        // frame — the measured 99%-of-a-core case. Only these variants are held to the frame
        // budget; every other event is a discrete state change and must land at once.
        //
        // #472: the CHILD side of the same law. A busy child's `AgentTextDelta` arrives in
        // hundreds, and its `AgentToolCall`/`AgentToolOutput` several times a second; every one of
        // them painted a frame, which is the panel flapping the issue still reports after the
        // compact-row and erase-cadence fixes. They are budgeted for exactly the reason the lead's
        // deltas are: the state (the child's transcript, its row's count and call list) is applied
        // on EVERY event, and only the paint is held, so one frame carries the burst.
        //
        // The child's lifecycle edges (`AgentStarted`, `AgentSettled`, `AgentFinished`) and its
        // block boundaries (`AgentRoundFinished`, which SEALS the streaming text, and the unused
        // `AgentToolFinished`) are deliberately NOT here: a child starting or finishing is the
        // discrete change the operator is watching for, so it must never wait for a tick.
        let streamed = matches!(
            &event,
            UiEvent::AssistantTextDelta { .. }
                | UiEvent::ThinkingDelta { .. }
                | UiEvent::ToolOutputDelta { .. }
                | UiEvent::AgentTextDelta { .. }
                | UiEvent::AgentThinkingDelta { .. }
                | UiEvent::AgentToolCall { .. }
                | UiEvent::AgentToolOutput { .. }
        );
        // #472: a sub-agent lifecycle/tool/text event paints a CHILD-UPDATE frame. These are the
        // events an idle lead receives several times a second while its children run, and it is
        // idle for the whole time — so without this flag every one of them took the full-clear path
        // in `draw`. See `child_frame` for why that was both the flapping and the intermittent
        // blank. `AgentTextDelta` is included deliberately: a child's ANSWER streams in hundreds of
        // deltas, so leaving it out would keep a full erase on the fastest child path of all.
        // `AgentThinkingDelta` is the same stream one step earlier — the child's reasoning arrives
        // just as fast — so it takes the child-frame path too (and, above, the same budget).
        if matches!(
            &event,
            UiEvent::AgentStarted { .. }
                | UiEvent::AgentToolCall { .. }
                | UiEvent::AgentToolFinished { .. }
                | UiEvent::AgentToolOutput { .. }
                | UiEvent::AgentRoundFinished { .. }
                | UiEvent::AgentTextDelta { .. }
                | UiEvent::AgentThinkingDelta { .. }
                | UiEvent::AgentSettled { .. }
                | UiEvent::AgentFinished { .. }
        ) {
            *self.child_frame.lock().unwrap() = true;
        }
        match event {
            UiEvent::TurnStarted { turn } => {
                // T-24: a turn that ended mid-reasoning still has a live block — commit it before
                // the new turn's frame, so its rows are not reclaimed by the next block's anchor.
                self.seal_thinking_block();
                // #12: the bottom row becomes the live spinner for this turn's life. Clear any
                // lingering stop label (from the previous turn) so `status` does not out-rank the
                // working row, and record the wall-clock start so the elapsed column ticks.
                self.set_status(String::new());
                // #767: a turn is running again, so the turn is no longer the operator's.
                *self.waiting_for_you.lock().unwrap() = false;
                *self.working.lock().unwrap() = Some((turn, TurnMetrics::default()));
                *self.turn_started.lock().unwrap() = Some(Instant::now());
                // #437: a new turn starts with no call in flight. A previous turn that ended
                // without its finish events (a cancel) must not rename THIS turn's verb.
                *self.tools_in_flight.lock().unwrap() = 0;
                // #370: the tree is a liveness cue for THIS turn. A finished child's row would
                // otherwise sit in the pane for the rest of the session, reappearing beside every
                // later spawn — the row that showed an hours-old "elapsed".
                self.agent_rows
                    .lock()
                    .unwrap()
                    .retain(|a| a.finished.is_none());
                // #387: a finished agent's transcript stays viewable until this next user turn,
                // matching its row. Drop the dead ones together so neither table outlives the
                // other (a transcript with no row could never be selected anyway).
                let live: Vec<String> = self
                    .agent_rows
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|a| a.agent_id.clone())
                    .collect();
                self.agent_transcripts
                    .lock()
                    .unwrap()
                    .retain(|id, _| live.contains(id));
                // #387: a view left on an agent this turn removed falls back to main (and gets
                // main's saved scroll back) instead of rendering an empty pane.
                let current = self.view.lock().unwrap().clone();
                if let View::Agent(id) = current {
                    if !live.contains(&id) {
                        self.switch_view(View::Main);
                    }
                }
                self.seal_assistant_block();
            }
            // The user's own turn, attributed (#145). Drawn as its own line with the `You:` label
            // so the transcript shows who is speaking and the user's message is never invisible.
            UiEvent::UserTurn { text, .. } => {
                self.push_user_turn(&text);
            }
            // #799: an inbound peer message opened this turn. It is an EXCHANGE (a rule opens it,
            // like the operator's) but attributed `<peer:name>` in the user speaker's colour, so
            // the operator sees at a glance that a colleague, not they, asked — the name is
            // self-asserted, and the two turn shapes must never be confusable (§1).
            UiEvent::PeerTurn { from, text, .. } => {
                self.yield_splash();
                self.seal_thinking_block();
                self.push_exchange_rule();
                let theme = self.theme.lock().unwrap().clone();
                let style = Style::default().fg(theme.resolve(Token::SpeakerUser));
                let mut lines = text.split('\n');
                if let Some(first) = lines.next() {
                    self.push_styled(vec![Span::styled(
                        format!("<peer:{from}> {first}"),
                        style.add_modifier(Modifier::BOLD),
                    )]);
                }
                // Continuations hang under the body, past the `<peer:>` attribution.
                let indent = " ".repeat(7 + from.chars().count());
                for cont in lines {
                    self.push_styled(vec![Span::styled(format!("{indent}{cont}"), style)]);
                }
                self.seal_assistant_block();
            }
            // #891: a message submitted mid-turn. Drawn AT ONCE as the operator's own row, dimmed
            // and behind a `(queued)` marker, so they can see what they queued, that it is still
            // waiting, and that they typed it right. It is a real user block — it opens the
            // exchange rule — because the delivery below only rewrites this row's SPANS and never
            // has to move or re-open anything.
            UiEvent::QueuedPending { seq, text, .. } => {
                self.yield_splash();
                self.seal_thinking_block();
                self.push_exchange_rule();
                let theme = self.theme.lock().unwrap().clone();
                let style = Style::default().fg(theme.resolve(Token::SpeakerUser));
                // One row per physical line, matching how the promoted user row renders, so the
                // rewrite below never changes the row count and nothing has to be spliced.
                let pad = " ".repeat(USER_QUEUED.len());
                let mut rendered = Vec::new();
                let mut lines = text.split('\n');
                if let Some(first) = lines.next() {
                    rendered.push(format!("{USER_QUEUED}{USER_PROMPT}{first}"));
                }
                for cont in lines {
                    rendered.push(format!("{pad}{USER_CONT}{cont}"));
                }
                let row = self.transcript.lock().unwrap().len();
                for line in &rendered {
                    self.push_styled(vec![Span::styled(
                        line.clone(),
                        style.add_modifier(Modifier::DIM),
                    )]);
                }
                self.queued_rows.lock().unwrap().insert(
                    seq,
                    QueuedRow {
                        row,
                        written: rendered,
                        delivered: false,
                    },
                );
                self.seal_assistant_block();
            }
            // #891: the model received it. Rewrite the pending row in place as the ordinary user
            // row — same position, now solid and without the marker — so the steer shows on the
            // grid exactly once (#332) and never as a second row.
            UiEvent::QueuedDelivered { seq, text, .. } => {
                // No pending row means this prompt was never typed into the pane (a fired
                // schedule, a team inbox drain), so there is nothing to rewrite: draw the turn
                // normally. Either way the text lands on the grid exactly once.
                if !self.promote_queued_row(seq, &text) {
                    self.push_user_turn(&text);
                }
            }
            // #891: the queue was dropped. Keep the row and say so, rather than letting the text
            // vanish and leaving the operator to wonder whether it went.
            UiEvent::QueuedDropped { seq, merged, .. } => {
                self.drop_queued_row(seq, if merged { USER_MERGED } else { USER_DROPPED });
            }
            // #846: a replayed harness nudge. Live these are notices, so a restored screen must
            // draw the same `-!-` row rather than a `<nick>` line with words the operator never
            // typed. No exchange rule: a meta turn continues the open turn.
            UiEvent::MetaTurn { text, .. } => {
                self.seal_thinking_block();
                self.push_notice(&text);
                self.seal_assistant_block();
            }
            UiEvent::ThinkingDelta { turn, text } => {
                // Reasoning tokens count as output for the stall cue (#295-U2): a turn that is
                // still thinking is not stalled.
                self.note_token_activity(turn);
                // T-24: accumulate then re-render the reasoning block in place, the same
                // progressive model as assistant text (#189). The first delta anchors the block at
                // the current tail — after any assistant text already open (defensive: reasoning
                // precedes the answer), which is committed rather than reclaimed by the re-render.
                let opening = {
                    let mut buf = self.thinking_buf.lock().unwrap();
                    let opening = buf.is_empty();
                    buf.push_str(&text);
                    opening
                };
                if opening {
                    self.seal_assistant_block();
                    // #358: the block's clock starts with its first token, so the collapsed row
                    // can say `▸ thought 42s` once the reasoning is sealed.
                    *self.thinking_started.lock().unwrap() = Some(Instant::now());
                    // Read the tail first, then move the anchor: never hold `thinking_start`
                    // while waiting on the transcript (the key reader locks both).
                    let tail = self.transcript.lock().unwrap().len();
                    *self.thinking_start.lock().unwrap() = tail;
                    *self.thinking_len.lock().unwrap() = 0;
                }
                self.render_thinking(true);
            }
            UiEvent::ThinkingDone { .. } => {
                // Draw the whole block (unclipped) and commit its row range, so `Ctrl-R` can
                // expand or collapse it once the answer has started.
                self.render_thinking(false);
                self.seal_thinking_block();
            }
            UiEvent::AssistantTextDelta { turn, text } => {
                // #295-U2 stall cue: streamed text is a new token — the verb must stay unreddened
                // while the answer is flowing, and go red only when it stops.
                self.note_token_activity(turn);
                self.seal_thinking_block();
                // Accumulate then RE-RENDER the message in place (#189): plain text appears on the
                // first delta (never withheld until the message ends — that blanked a completed
                // turn, gate7/gate8), and markdown structure — a pipe table — resolves as soon as it
                // is recognisable, as more text arrives. #478: the re-render is DEFERRED to the next
                // frame (`flush_stream_render`), so a delta the frame budget holds back costs a
                // buffer push instead of a full markdown pass over the whole in-flight message.
                self.assistant_buf.lock().unwrap().push_str(&text);
                self.rerender_assistant();
            }
            UiEvent::AssistantTextDone { .. } => {
                self.seal_thinking_block();
                // The text is already drawn progressively, but the partial final line was hidden
                // while streaming (T-18) — draw the WHOLE message now that the turn is complete, so
                // the committed transcript carries every line. Sealing ends this message block, so
                // the next one (e.g. the answer after a tool call) starts fresh (#186).
                self.render_assistant(false);
                // #790: the block's own trailing newlines are already stripped in the renderer,
                // so this row is the ENTIRE inter-block gap and it is a theme decision — the irc
                // theme hangs a reply under its own `[hh:mm] <jack>` header, which separates on
                // its own, while the default themes keep one blank row. This is the only blank
                // push of its kind in the file.
                if self.seal_assistant_spacer() {
                    self.push_line(String::new());
                }
                self.seal_assistant_block();
            }
            UiEvent::AssistantDiscarded { cause, .. } => {
                // #515 gap 1: the draft reached the pane before the language guard could reject it
                // (the text streams while it is generated; the guard runs when the call ends). It
                // is on screen already, so un-paint it and leave one marker in its place.
                self.seal_thinking_block();
                self.seal_discarded_draft(&cause);
            }
            // #295-U2: the provider's accounting for the turn's current model call feeds the live
            // status row. Only the counts are stored — `draw` recomputes the elapsed column from
            // `turn_started` on every redraw, so the row keeps ticking between usage frames. A
            // frame for a turn that is no longer in flight is dropped rather than resurrecting a
            // stale row.
            UiEvent::UsageUpdated {
                turn,
                input_tokens,
                output_tokens,
            } => {
                let elapsed = self.turn_elapsed_ms();
                // #431 (T2-5): the context used percentage is derived from this call's prompt size
                // and the declared window. Computed before taking the `working` lock so the two
                // mutexes are never held together.
                let context_pct = self.context_used_pct(input_tokens);
                let mut working = self.working.lock().unwrap();
                if let Some((live_turn, metrics)) = working.as_mut() {
                    if *live_turn == turn {
                        // A completion-count increase is a new token for the stall cue as well.
                        if output_tokens > metrics.output_tokens {
                            metrics.last_token_at_ms = Some(elapsed);
                        }
                        metrics.input_tokens = input_tokens;
                        metrics.output_tokens = output_tokens;
                        metrics.context_used_pct = context_pct;
                    }
                }
            }
            UiEvent::ToolCallRequested {
                call_id,
                name,
                input,
                ..
            } => {
                self.seal_thinking_block();
                self.tool_names
                    .lock()
                    .unwrap()
                    .insert(call_id.clone(), name.clone());
                // #295 gap 4: a `TodoWrite` call IS the model's task list, so the live one is
                // replaced from its arguments here — at REQUEST time, because the arguments are
                // what the model is asking for; the result only reports that it was written. The
                // renderer is otherwise blind to tool arguments, so this is the one place the
                // checklist is readable without parsing a rendered transcript row back.
                if name == "TodoWrite" {
                    self.capture_tasks(&input);
                }
                // #319: the call opens a live card in the pinned activity pane — its own visual
                // layer with a fixed-height tail. The transcript stays clean: the card collapses to
                // one badge line when the call finishes, and the full output is one key away.
                self.card_start(&call_id, &name, &input);
                self.seal_assistant_block();
            }
            // #437: a call is EXECUTING — the model is not. The row names the command for the
            // call's whole duration; the count is what the draw reads, so a nested/multiple call
            // keeps the verb until the last one finishes.
            UiEvent::ToolCallStarted { .. } => {
                *self.tools_in_flight.lock().unwrap() += 1;
            }
            UiEvent::ToolOutputDelta { call_id, chunk } => {
                self.card_delta(&call_id, &chunk);
            }
            UiEvent::ToolCallFinished {
                call_id, outcome, ..
            } => {
                // #437: the call returned, so the row goes back to the turn's own verb. Saturating:
                // a finish for a call this renderer never saw start (a replayed transcript, a
                // denied-before-start call) must not wrap the counter and pin `Running…` forever.
                let mut in_flight = self.tools_in_flight.lock().unwrap();
                *in_flight = in_flight.saturating_sub(1);
                drop(in_flight);
                self.seal_thinking_block();
                self.card_finish(&call_id, &outcome);
                self.seal_assistant_block();
            }
            UiEvent::AgentStarted {
                agent_id,
                kind,
                label,
            } => {
                {
                    let mut agents = self.agent_rows.lock().unwrap();
                    // #370: the child's own start is the row's ONLY producer, and its spawn id is
                    // the identity every later child event carries — so this is also the row's
                    // clock: the elapsed figure measures this run, not the age of a dispatch line.
                    // A repeated lifecycle event for a child already in the tree changes nothing.
                    if !agents.iter().any(|a| a.agent_id == agent_id) {
                        agents.push(AgentRow {
                            agent_id: agent_id.clone(),
                            kind: kind.clone(),
                            label: truncate_label(&label),
                            started: Instant::now(),
                            finished_at: None,
                            finished: None,
                            fail_detail: None,
                            settled: false,
                            children: Vec::new(),
                            tools: 0,
                        });
                    }
                }
                // #120 crit 4: a pooled subtask's start is the one event that names a row of the
                // armed round, so it is also where the footer's per-row state begins. Keyed on the
                // child's own spawn id, which is what every later lifecycle event carries. Gated on
                // an armed wait — a plain `general-purpose` child is not graph work and must not
                // enter the round list.
                if self.pool_wait.is_armed() {
                    if let Some(node) = label.strip_prefix(GRAPH_SUBTASK_LABEL) {
                        self.pool_wait.set_row(
                            &agent_id,
                            node.trim(),
                            crate::SubtaskState::Running,
                        );
                    }
                }
                // #387: open the child's own transcript with its brief, so the cycle view names
                // what the agent was asked to do before its first token arrives.
                let theme = self.theme.lock().unwrap().clone();
                let mut transcripts = self.agent_transcripts.lock().unwrap();
                let transcript = transcripts.entry(agent_id).or_default();
                if transcript.lines.is_empty() {
                    transcript.lines.push(Line::from(vec![
                        Span::styled(
                            kind,
                            Style::default()
                                .fg(theme.resolve(Token::SpeakerJack))
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("\u{b7} {label}"),
                            Style::default().fg(theme.resolve(Token::DimDetail)),
                        ),
                    ]));
                    transcript.assistant_start = transcript.lines.len();
                }
            }
            UiEvent::AgentToolCall {
                agent_id,
                call_id,
                name,
                input,
            } => {
                let summary = tool_render::card_summary(&name, &input);
                // #782: a child's call is the pool's progress while the main thread waits on it,
                // so the row's tool figure moves instead of sitting frozen. Armed-only (the
                // snapshot is `None` after `clear`), and read as a plain counter bump.
                self.pool_wait.bump_tool();
                {
                    let mut agents = self.agent_rows.lock().unwrap();
                    if let Some(agent) = agents.iter_mut().find(|a| a.agent_id == agent_id) {
                        agent.tools += 1;
                        agent.children.push(summary.clone());
                        // Keep the tree's child list short; the count figure still tells the whole
                        // story and the tree is a liveness cue, not a log.
                        let excess = agent.children.len().saturating_sub(2);
                        if excess > 0 {
                            agent.children.drain(0..excess);
                        }
                    }
                }
                // #387: the same call is a row in the child's own transcript, where its output
                // will land beneath it.
                let theme = self.theme.lock().unwrap().clone();
                let mut transcripts = self.agent_transcripts.lock().unwrap();
                let fold_budget = self.answer_fold_budget();
                transcripts.entry(agent_id).or_default().push_tool_call(
                    &call_id,
                    &summary,
                    &theme,
                    fold_budget,
                );
            }
            UiEvent::AgentToolFinished { .. } => {}
            UiEvent::AgentTextDelta { agent_id, text } => {
                let theme = self.theme.lock().unwrap().clone();
                let mut transcripts = self.agent_transcripts.lock().unwrap();
                let transcript = transcripts.entry(agent_id).or_default();
                transcript.finish_thinking(&theme);
                if transcript.assistant_buf.is_empty() {
                    transcript.assistant_start = transcript.lines.len();
                }
                transcript.assistant_buf.push_str(&text);
                let fold_budget = self.answer_fold_budget();
                transcript.render_assistant(&theme, true, fold_budget);
            }
            UiEvent::AgentThinkingDelta { agent_id, text } => {
                let theme = self.theme.lock().unwrap().clone();
                let mut transcripts = self.agent_transcripts.lock().unwrap();
                let transcript = transcripts.entry(agent_id).or_default();
                if transcript.thinking_buf.is_empty() {
                    transcript.finish_assistant(&theme, self.answer_fold_budget());
                    transcript.thinking_start = transcript.lines.len();
                }
                transcript.thinking_buf.push_str(&text);
                transcript.render_thinking(&theme, true);
            }
            UiEvent::AgentToolOutput {
                agent_id,
                call_id,
                content,
                is_error,
            } => {
                let theme = self.theme.lock().unwrap().clone();
                let mut transcripts = self.agent_transcripts.lock().unwrap();
                transcripts
                    .entry(agent_id)
                    .or_default()
                    .push_tool_output(&call_id, &content, is_error, &theme);
            }
            UiEvent::AgentRoundFinished { agent_id } => {
                let theme = self.theme.lock().unwrap().clone();
                let mut transcripts = self.agent_transcripts.lock().unwrap();
                if let Some(transcript) = transcripts.get_mut(&agent_id) {
                    transcript.finish_thinking(&theme);
                    transcript.finish_assistant(&theme, self.answer_fold_budget());
                }
            }
            UiEvent::AgentFinished {
                agent_id,
                ok,
                detail,
            } => {
                // #120 crit 4: the row's verdict, so the footer stops claiming a finished subtask
                // is running. Set BEFORE the early-`None` lookup below, because the round list is
                // keyed on the same id and must advance even if the tree row has already gone.
                if self.pool_wait.is_armed() {
                    // `ok` alone is not the verdict: an Esc-cancelled child reports `ok` (the stop
                    // is the operator's, the findings it already gathered are real) and carries
                    // the marker in `detail`. Without this arm the row of a subtask the operator
                    // just stopped reads `done` — the one exit path crit 4 has to show.
                    let state = if detail.as_deref() == Some(crate::SUBTASK_CANCELLED_DETAIL) {
                        crate::SubtaskState::Cancelled
                    } else if ok {
                        crate::SubtaskState::Done
                    } else {
                        crate::SubtaskState::Exhausted
                    };
                    self.pool_wait.advance_row(&agent_id, state);
                }
                let mut agents = self.agent_rows.lock().unwrap();
                if let Some(agent) = agents.iter_mut().find(|a| a.agent_id == agent_id) {
                    agent.finished = Some(ok);
                    // #295 U3, one layer out: keep the join's reason so the header can say why.
                    agent.fail_detail = detail;
                    // #370: the elapsed figure is the child's run time, so it stops here.
                    agent.finished_at = Some(Instant::now());
                }
            }
            // #433: the child's loop stopped, but its outcome event is still behind the §13 memory
            // write. Stop claiming the child is working — the footer stops naming it and the tree
            // drops its live mark — while leaving the verdict to `AgentFinished`. The clock stops
            // here too: the instant this event describes is when the child's work ended.
            UiEvent::AgentSettled { agent_id } => {
                // #120 crit 4: the child's loop stopped, so the footer stops saying it is running
                // without yet claiming its verdict (that is `AgentFinished`'s).
                if self.pool_wait.is_armed() {
                    self.pool_wait
                        .advance_row(&agent_id, crate::SubtaskState::Settled);
                }
                let mut agents = self.agent_rows.lock().unwrap();
                if let Some(agent) = agents.iter_mut().find(|a| a.agent_id == agent_id) {
                    agent.settled = true;
                    agent.finished_at = agent.finished_at.or_else(|| Some(Instant::now()));
                }
            }
            UiEvent::Notice { message, .. } => {
                self.seal_thinking_block();
                self.push_notice(&message);
                self.seal_assistant_block();
            }
            // #757: a BLOCK notice keeps one row per SOURCE line. It is a separate event because
            // `Notice` is one row BY CONTRACT: several of its producers carry newlines on purpose
            // (a child's `header\nbody`, a monitor's `header\noutput`), and welding those is what
            // #685 fixed -- they group by matching their welded text. Only a producer that means
            // "this is a table" emits this, so the two shapes cannot collide.
            UiEvent::NoticeBlock { message } => {
                self.seal_thinking_block();
                let theme = self.theme.lock().unwrap().clone();
                let color = theme.resolve(Token::DimDetail);
                self.push_notice_block(theme.is_irc(), color, &message);
                self.seal_assistant_block();
            }
            // #736: a report is rendered VERBATIM -- one row per `\n`, no token rewritten. It
            // reaches `push_line`, not `push_notice`, so `notice::shorten` never sees it: that
            // function replaces every uuid with `<id>` and welds newlines into spaces, which is
            // exactly what destroyed `/takeover`'s listing and its resume line.
            UiEvent::Report { text } => {
                self.seal_thinking_block();
                for line in text.split('\n') {
                    self.push_line(line.to_string());
                }
                self.seal_assistant_block();
            }
            UiEvent::Error { message } => {
                self.seal_thinking_block();
                self.push_line(format!("[error] {message}"));
                self.seal_assistant_block();
            }
            UiEvent::TurnFinished {
                stop_reason,
                detail,
                ..
            } => {
                // T-24: an aborted turn may still have an open reasoning block; commit it so its
                // rows survive the next turn's anchor.
                self.seal_thinking_block();
                // The turn's spinner ends (#12): drop the working row so the bottom row falls back
                // to the idle hints, then show the stop label as precedence when there is one.
                *self.working.lock().unwrap() = None;
                *self.turn_started.lock().unwrap() = None;
                // #685: the live notice was this turn's surface; the report itself becomes a pane
                // row now, so the row must not keep advertising a notice the transcript owns.
                *self.live_notice.lock().unwrap() = None;
                // #437: a turn's end closes its counters. A cancelled call may never deliver its
                // `ToolCallFinished`, and a stale count would rename the NEXT turn's verb.
                *self.tools_in_flight.lock().unwrap() = 0;
                // #891: drop the queued-prompt bindings this turn has settled. A promoted row is
                // done; a still-pending one belongs to a prompt the cancelled turn put back on the
                // queue, and the next turn re-promotes it, so it stays.
                self.queued_rows
                    .lock()
                    .unwrap()
                    .retain(|_, row| !row.delivered);
                // #293 (T-07): the same abandoned call would otherwise keep a live card that never
                // reaches the transcript, so its header — the only row saying what Jack was doing
                // when the turn stopped — would be lost. Commit it now, marked interrupted.
                self.flush_interrupted_calls();
                // #290: the specific cause wins over the generic label — a failed turn must say
                // WHY, not just "failed". Both are plain English; the wire spelling (`end_turn`,
                // …) is never drawn (#145), and a normal end renders an empty line.
                let label = detail
                    .clone()
                    .or_else(|| stop_reason.footer().map(str::to_string))
                    .unwrap_or_default();
                self.set_status(label);
                // #767: the turn is over and nothing is running — say so on the row, so a turn that
                // ENDED reads as ended. This includes a turn that stopped too early: that is the
                // case the operator could not tell apart, and the row is how they can.
                *self.waiting_for_you.lock().unwrap() = true;
            }
            // #433: the core's model loop has stopped. Drop the live row NOW rather than waiting
            // for `TurnFinished`, which cannot arrive until the caller has persisted the reply —
            // and, before it, until the §13 turn-end memory write has returned from a
            // synchronous SAGE call. Guarded on the turn id so a settle that arrives late can
            // never clear a NEWER turn's row.
            //
            // The stop label is deliberately NOT set here: the cause is known only to the caller
            // and travels with `TurnFinished`, which re-clears (idempotently) and labels.
            UiEvent::TurnSettled { turn } => {
                self.seal_thinking_block();
                let mut working = self.working.lock().unwrap();
                if working
                    .as_ref()
                    .is_some_and(|(live_turn, _)| *live_turn == turn)
                {
                    *working = None;
                    *self.turn_started.lock().unwrap() = None;
                    // #437: the settle closes this turn's call counters too — see `TurnFinished`.
                    *self.tools_in_flight.lock().unwrap() = 0;
                }
            }
            // #471: the session's live monitor count. The row reads it on the next paint; the
            // count itself is the sink's, so this arm only stores what the runner pushed.
            //
            // #617: the same event now carries the watches as ROWS, from the one registry read
            // that produced the count, so the panel can list a watch under the `description` it
            // was armed with. They are held apart from `background_rows`: the two lists have
            // different producers and neither may overwrite the other.
            // #819: the armed-schedule count. It shares this spot because it is the same shape of
            // fact — a live-row figure the renderer cannot derive — and it is drawn at rest, so a
            // cleared count has to reach the bar on its own (the `notice` flag above covers that).
            UiEvent::SchedulesChanged { count } => {
                *self.schedules.lock().unwrap() = count;
            }
            UiEvent::MonitorsChanged { count, rows } => {
                *self.monitors.lock().unwrap() = count;
                *self.monitor_rows.lock().unwrap() = rows;
                // #617: a push can shrink the list under an open panel, so the cursor is brought
                // back inside the live set on EVERY change — a watch that exits while the panel is
                // open must not leave the stop key aimed past the end.
                //
                // Deliberately NOT closing the panel here when the watches drop to zero: the panel
                // lists detached children too, and the draw path already closes it once BOTH lists
                // are empty. Closing on the monitors' count alone would shut a panel that still has
                // live children to show.
                self.clamp_background_selection();
            }
            // #798: the persistent memory-hold marker. State, not a notice — it stays on the row
            // until a write commits again (`marker: None`), so a session that has been holding for
            // weeks looks different from one that held a single cold-judge blip.
            UiEvent::MemoryHold { marker } => {
                // A push is only a repaint: the marker is carried on every frame while the gate
                // is holding, so there is no panel or cursor to re-clamp here.
                *self.memory_hold.lock().unwrap() = marker;
                self.draw();
            }
            // #295 gap 2: the session's live detached-children count. Same shape as the monitors
            // arm above — the registry owns the number, this only stores what the runner pushed.
            UiEvent::BackgroundTasksChanged { count, rows } => {
                *self.background_tasks.lock().unwrap() = count;
                // #295 gap 2b: the rows arrive on the SAME event as the count, from the same
                // registry read, so the figure and the list behind `ctrl+b` cannot drift apart.
                // A push with nothing live closes an open panel rather than leaving a view of
                // nothing on screen (the task list does the same when its list empties).
                let empty = rows.is_empty();
                *self.background_rows.lock().unwrap() = rows;
                if empty {
                    *self.background_list_open.lock().unwrap() = false;
                }
            }
            // #295 gap 5: how much history the last request left off the wire. Stored, like the
            // two counts above — the header draws it on the next paint.
            UiEvent::HistoryFolded { older } => {
                *self.folded_history.lock().unwrap() = older;
            }
            UiEvent::RunResult { .. } => {}
        }
        // #478 / #472: hold a streamed delta — the lead's or a child's — to the frame budget;
        // every other event, including a child's lifecycle edges, paints immediately.
        self.paint(streamed);
    }

    async fn next_input(&self) -> InputEvent {
        // Drain a queued input (#77). The live key reader that feeds this queue from a real
        // terminal lands with the interactive runner; an empty queue is a non-interactive
        // renderer, which quits (fail-safe, matching the shell's prior behavior).
        self.input_queue
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(InputEvent::Quit)
    }

    async fn request_permission(&self, request: PermissionRequest) -> PermissionDecision {
        // Build the dialog from the observed pins (§5/§5.1) and show it as an overlay.
        self.render_permission(&request);

        // Take the answer if one is queued; the live key capture that selects an option is the
        // input loop of #77. Until then, no queued answer is a fail-closed deny.
        let decision = self
            .scripted_decisions
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(PermissionDecision::Deny {
                feedback: Some("tui: no answer (key capture lands in #77)".into()),
            });

        // Clear the dialog and redraw the transcript now that the prompt is answered.
        *self.pending_dialog.lock().unwrap() = None;
        self.draw();
        decision
    }

    async fn request_rewind(&self, checkpoints: &[Checkpoint]) -> RewindChoice {
        // Build the picker and show it as an overlay; the untracked note and any flagged paths are
        // drawn with it (see `RewindDialog::lines_with_cursor`).
        self.render_rewind(checkpoints);

        // Take the answer if one is queued; the live key capture that selects a checkpoint is the
        // input loop of #77. Until then, no queued answer is a fail-safe cancel (restore nothing).
        let choice = self
            .scripted_rewinds
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(RewindChoice::Cancel);

        // Clear the picker and redraw the transcript now that the prompt is answered.
        *self.pending_rewind.lock().unwrap() = None;
        self.draw();
        choice
    }

    async fn request_question(&self, questions: Vec<crate::DialogQuestion>) -> QuestionOutcome {
        // Draw the question and leave it up for the key reader to answer (#431).
        self.render_question(questions);

        // No queued answer and no keystroke is a fail-safe decline: a question is never answered on
        // the human's behalf. The live path is render + `apply_question_key` from the key reader,
        // which clears the dialog itself; this arm is the non-interactive fallback.
        *self.pending_question.lock().unwrap() = None;
        self.draw();
        QuestionOutcome::Declined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Key;
    use ratatui::backend::TestBackend;

    /// A buffer as text (one string per row, no trailing spaces trimmed).
    fn buffer_text(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// The current frame as text (one string per terminal row) — reads the `TestBackend` buffer
    /// directly (the generic `Backend` trait exposes no `buffer()`; the concrete one does).
    fn frame(ui: &TuiUi<TestBackend>) -> String {
        ui.draw();
        let term = ui.terminal.lock().unwrap();
        buffer_text(term.backend().buffer())
    }

    /// The STATUS ROW of a fresh frame (#835). The footer is the last drawn row, so this reads it
    /// there rather than searching the whole frame — a notice's words can also appear in the
    /// transcript, and a whole-frame `contains` would pass on that copy alone.
    fn status_of(ui: &TuiUi<TestBackend>) -> String {
        let text = frame(ui);
        text.lines()
            .last()
            .map(|l| l.trim_end().to_string())
            .unwrap_or_default()
    }

    /// The BUBBLE STRIP of a frame — the cells bubbles rise through, which is the art's right edge
    /// plus `BUBBLE_COLUMNS`. Scoped this way because a bubble glyph (`o`, `°`, `∘`, `·`) is not
    /// unique to a bubble: the `-!-` info column beside it spells "for commands", whose `o` made a
    /// whole-frame `contains('o')` read as a bubble that had survived and reddened this test in CI
    /// while it passed locally.
    fn bubble_strip(ui: &TuiUi<TestBackend>) -> String {
        let text = frame(ui);
        let lo = crate::splash::IRC_ART_WIDTH;
        let hi = lo + crate::splash::BUBBLE_COLUMNS;
        text.lines()
            .take(crate::splash::IRC_ART_HEIGHT)
            .map(|l| l.chars().skip(lo).take(hi - lo).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The terminal cursor the last frame parked (#738): `TestBackend` records the position
    /// `set_cursor_position` wrote, so this is exactly where the operator's caret would blink.
    fn cursor_pos(ui: &TuiUi<TestBackend>) -> (u16, u16) {
        let mut term = ui.terminal.lock().unwrap();
        let pos = term.get_cursor_position().expect("cursor position");
        (pos.x, pos.y)
    }

    /// What the renderer **last painted**, without painting again (#437). `frame` draws first, so
    /// it can never distinguish "the last event repainted the row" from "this read did"; a redraw
    /// that only happens because the assertion asked for it would prove nothing.
    fn painted(ui: &TuiUi<TestBackend>) -> String {
        let term = ui.terminal.lock().unwrap();
        buffer_text(term.backend().buffer())
    }

    /// Write a witness line to fd 2 DIRECTLY: libtest captures the Rust print macros and hides
    /// them for a PASSING test, so this is what reaches the CI trace.
    ///
    /// #586: the payload and its newline go out in ONE `write_all`, and that is load-bearing. fd 2
    /// is UNBUFFERED, so `writeln!` is two syscalls — the text, then the `\n` — and libtest runs
    /// each test on its own thread while printing `test <name> ... ` (no newline) from the harness
    /// thread. Two writes leave a window in which the harness lands BETWEEN them, which is exactly
    /// the trace on pipeline 10539:
    ///     #513 live status row: "…exit"test tui::tests::join_rows_joins_a_soft_wrap_and_trims_padding ...
    ///     ok
    /// The arm ran and passed, but its result row no longer started at column 0 and the job's
    /// arm-floor grep counted 146 of 147. One write cannot be split, so this writer can no longer
    /// manufacture that shape.
    fn witness(line: &str) {
        use std::io::Write as _;
        let mut err = std::io::stderr();
        let _ = err.write_all(format!("{line}\n").as_bytes());
        let _ = err.flush();
    }

    /// #513: the FIRST frame on the real terminal paints before the launch has spawned its key
    /// reader (the SAGE/hunch/tool setup runs in between). It must render the composer INERT with
    /// a `starting…` status hint, not the live key hints — otherwise the screen looks ready while
    /// every keystroke sits in the tty buffer. The same frame, once the reader is live, must carry
    /// the idle hints again. Both assertions read the drawn `TestBackend` buffer, so they witness
    /// what an operator would see rather than a private flag.
    #[test]
    fn composer_paints_starting_until_the_key_reader_is_live() {
        let ui = TuiUi::new_starting(TestBackend::new(80, 24));
        assert!(!ui.input_live(), "a starting renderer must begin inert");

        let inert = frame(&ui);
        witness(&format!(
            "#513 inert status row: {:?}",
            inert.lines().last().unwrap_or("")
        ));
        assert!(
            inert.contains("starting\u{2026}"),
            "the inert frame must say `starting…`:\n{inert}"
        );
        assert!(
            !inert.contains("\u{2191}\u{2193} scroll"),
            "the inert frame must NOT advertise live key bindings:\n{inert}"
        );

        // The launch calls this once `spawn_key_reader` has started owning the tty.
        ui.set_input_live(true);
        assert!(ui.input_live(), "the reader is live after the clear");

        let live = frame(&ui);
        witness(&format!(
            "#513 live status row: {:?}",
            live.lines().last().unwrap_or("")
        ));
        assert!(
            !live.contains("starting\u{2026}"),
            "the `starting…` hint must clear when input goes live:\n{live}"
        );
        assert!(
            live.contains("\u{2191}\u{2193} scroll"),
            "the live frame must draw the idle key hints:\n{live}"
        );
    }

    /// #513: the state is a toggle, not a one-way constructor option — `set_input_live(false)`
    /// repaints the inert composer. This is the round trip the transition relies on: the launch
    /// clears the state, and a test (or a future restart path) can set it again.
    #[test]
    fn set_input_live_repaints_both_states() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        assert!(ui.input_live(), "an ordinary renderer is live from `new`");

        ui.set_input_live(false);
        let inert = frame(&ui);
        assert!(
            inert.contains("starting\u{2026}") && !inert.contains("\u{2191}\u{2193} scroll"),
            "setting input inert must repaint the starting state:\n{inert}"
        );

        ui.set_input_live(true);
        let live = frame(&ui);
        assert!(
            live.contains("\u{2191}\u{2193} scroll") && !live.contains("starting\u{2026}"),
            "setting input live must restore the idle hints:\n{live}"
        );
    }

    /// #295 U4: the permission mode must be observable **whichever** row can carry it.
    ///
    /// The badge sits right-aligned on the composer's first line, but it was only drawn when that
    /// line left it room — so a long composer made the mode vanish exactly while the operator was
    /// typing, the one moment the mode matters. The footer now carries it in that case, and the
    /// two rows are mutually exclusive: the mode is drawn once, never twice and never zero times.
    ///
    /// Both halves read the drawn `TestBackend` buffer, so they witness what an operator sees.
    #[test]
    fn the_permission_mode_survives_a_long_composer() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.set_permission_mode(crate::keymap::PermMode::BypassPermissions.label());
        let mode = crate::keymap::PermMode::BypassPermissions.label();

        // Short composer: the badge has room beside it, so the composer row carries the mode and
        // the footer must NOT repeat it — one statement of the mode, not two.
        ui.set_composer("hi");
        let short = frame(&ui);
        witness(&format!(
            "#295 U4 short-composer status row: {:?}",
            short.lines().last().unwrap_or("")
        ));
        assert!(
            short.contains(mode),
            "the mode must be named beside a short composer:\n{short}"
        );
        assert_eq!(
            short.matches(mode).count(),
            1,
            "the mode must be named exactly once when the badge has room:\n{short}"
        );

        // Long composer: no room beside the text, so the FOOTER must name the mode instead of the
        // badge silently disappearing. This is the case the fix exists for.
        let long = "x".repeat(60);
        ui.set_composer(long.as_str());
        let wide = frame(&ui);
        witness(&format!(
            "#295 U4 long-composer status row: {:?}",
            wide.lines().last().unwrap_or("")
        ));
        assert!(
            wide.contains(&"x".repeat(20)),
            "precondition: the long composer text must really be drawn:\n{wide}"
        );
        assert!(
            wide.contains(mode),
            "a long composer must not make the mode unobservable — the footer carries it:\n{wide}"
        );
        assert_eq!(
            wide.matches(mode).count(),
            1,
            "the mode must be named exactly once when the footer carries it:\n{wide}"
        );
    }

    /// #395: a transcript row that SHRINKS between frames must not leave the tail of the longer
    /// previous row in the pane. This is the exact defect the issue reports (`state: budgope`,
    /// `…resultsult`): a `[note]` line lands, and the rows after it are drawn shorter than the
    /// previous frame's, so the tail cells of the old row survive unless the pane is cleared
    /// before it is painted.
    ///
    /// The assertion is about the DRAWN FRAME (`frame()` reads the real `TestBackend` buffer), so
    /// it checks what the operator sees, not a helper's return value. It is deliberately sensitive
    /// to ANY surviving character of the old tail: `!contains("ZZZ")` fails on a partial merge,
    /// not only on the whole marker.
    ///
    /// LIMIT, measured (issue #395 reopen): this arm does NOT discriminate. `Terminal::swap_buffers`
    /// resets the back buffer, so each `Terminal::draw` frame starts blank and the shrunk row's
    /// tail cells are already blank before `paint_transcript_pane` runs. The discriminating arm is
    /// [`a_reused_frame_buffer_never_keeps_a_shrunk_rows_tail`], which paints into a buffer that is
    /// not reset — the path the pane's clear defends.
    #[test]
    fn a_shrunk_transcript_row_leaves_no_stale_cells() {
        let ui = TuiUi::new(TestBackend::new(40, 10));
        // Frame 1: one long row, far wider than the row that replaces it.
        ui.push_line("first row that is long ZZZSTALEZZZ");
        let long = frame(&ui);
        assert!(
            long.contains("ZZZSTALEZZZ"),
            "the long row must be drawn first:\n{long}"
        );

        // Frame 2: the SAME top row, now much shorter. Only `short` may appear on it.
        {
            let mut t = ui.transcript.lock().unwrap();
            t.clear();
            t.push(Line::from("short"));
            // The flag table is kept in lockstep with the rows (#295/U8), transcript first.
            let mut fr = ui.fold_rows.lock().unwrap();
            fr.clear();
            fr.push(FoldKind::Line);
        }
        ui.bump_transcript();
        let short = frame(&ui);
        assert!(
            short.contains("short"),
            "the short row must be drawn:\n{short}"
        );
        assert!(
            !short.contains("ZZZ"),
            "a shrunk row left the previous row's tail on screen (#395):\n{short}"
        );
    }

    /// #395 (reopen, note 21915): the DISCRIMINATING arm. The issue's defect needs a pane painted
    /// into a frame buffer that still holds the longer previous row — the non-resetting render
    /// path `paint_transcript_pane`'s clear defends, and the one the two-frame `TestBackend` arm
    /// above cannot reach (a `Terminal::draw` frame starts blank).
    ///
    /// This drives the PRODUCTION paint path (the same `paint_transcript_pane` `draw()` calls) over
    /// a buffer that already holds `ZZZSTALEZZZ`. Pre-fix code (body only, no `Clear`) leaves the
    /// tail in the buffer and this test fails on the `!contains("ZZZ")` assertion; the fixed code
    /// wipes the region first and it passes. The witness line names both markers for the CI trace.
    #[test]
    fn a_reused_frame_buffer_never_keeps_a_shrunk_rows_tail() {
        let area = Rect::new(0, 0, 40, 3);
        let mut buf = Buffer::empty(area);
        // The stale frame, as a non-resetting render path leaves it: the long row is already in
        // the buffer when the pane paints again.
        Paragraph::new(Line::from("first row that is long ZZZSTALEZZZ")).render(area, &mut buf);
        assert!(
            buffer_text(&buf).contains("ZZZSTALEZZZ"),
            "the long row must be in the reused buffer first:\n{}",
            buffer_text(&buf)
        );

        // The shrink: the SAME pane row is now "short", painted through the production path.
        paint_transcript_pane(&mut buf, area, vec![Line::from("short")], 0);
        let text = buffer_text(&buf);
        witness(&format!(
            "395-reused-buffer: short={} zzz_survived={}",
            text.contains("short"),
            text.contains("ZZZ")
        ));
        assert!(
            text.contains("short"),
            "the short row must be painted:\n{text}"
        );
        assert!(
            !text.contains("ZZZ"),
            "a reused frame buffer kept the previous row's tail (#395):\n{text}"
        );
    }

    /// #358: the keyboard focus marker replaces the focused row's OWN lead glyph in every form a
    /// collapsible row takes — the run/reasoning `▸`, an expanded reasoning `⋯`, a shaped call `»`,
    /// the generic `●`, and the shell-style `$`. The `$` arm only matches the LEAD, so a `$` inside
    /// a Bash command survives (matching any `$` was why a focused single-call row looked unfocused).
    #[test]
    fn the_focus_marker_covers_generic_and_shell_headers() {
        let rendered = |line: Line<'static>| -> String {
            mark_focus_row(line)
                .spans
                .iter()
                .map(|s| s.content.to_string())
                .collect()
        };
        assert_eq!(
            rendered(Line::from(format!("{THINK_GLYPH} thought 42s"))),
            format!("{FOCUS_GLYPH} thought 42s")
        );
        assert_eq!(
            rendered(Line::from("\u{00bb} read src/lib.rs")),
            format!("{FOCUS_GLYPH} read src/lib.rs")
        );
        assert_eq!(
            rendered(Line::from(format!(
                "{}sage_task do the thing",
                tool_render::TOOL_CALL
            ))),
            format!("{FOCUS_GLYPH} sage_task do the thing")
        );
        assert_eq!(
            rendered(Line::from("$ echo $HOME")),
            format!("{FOCUS_GLYPH} echo $HOME"),
            "the marker takes the lead `$`, never the one inside the command (#358)"
        );
        // A row with no lead glyph is still bolded (the fallback), never rewritten.
        assert_eq!(
            rendered(Line::from("plain prose")),
            "plain prose".to_string()
        );
    }

    /// #358: the reasoning fold is ONE line when collapsed — the duration, not a row per `⋯` — and
    /// the whole text when expanded. This is the seam the pty gates grade in the grid.
    #[test]
    fn thinking_fold_is_one_line_when_collapsed() {
        let theme = Theme::dark();
        let text = "first thought\nsecond thought\nthird thought";
        let collapsed =
            thinking_lines(text, true, &theme, Some(std::time::Duration::from_secs(42)));
        assert_eq!(
            collapsed.len(),
            1,
            "a collapsed thought must be one row (#358)"
        );
        let rendered: String = collapsed[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(rendered, format!("  {THINK_GLYPH} thought 42s"));
        let expanded = thinking_lines(
            text,
            false,
            &theme,
            Some(std::time::Duration::from_secs(42)),
        );
        assert_eq!(
            expanded.len(),
            3,
            "expanding must show every reasoning line (#358)"
        );
    }

    /// #295: a long reasoning block names its span the way the status row and the tool cards do.
    /// Before this a pill read `300s` while the call card beside it read `300.4s` and the live row
    /// `5m00s` — one span, three shapes. The sub-minute `42s` shape is pinned above.
    #[test]
    fn a_long_thought_names_its_span_in_the_minute_form() {
        let theme = Theme::dark();
        let collapsed = thinking_lines(
            "thinking",
            true,
            &theme,
            Some(std::time::Duration::from_millis(300_400)),
        );
        let rendered: String = collapsed[0]
            .spans
            .iter()
            .map(|s| s.content.as_ref())
            .collect();
        assert_eq!(rendered, format!("  {THINK_GLYPH} thought 5m00s"));
    }

    /// #295/U1: a long reasoning row folds under its own `⋯` instead of restarting at column 0.
    ///
    /// Under `Wrap { trim: false }` an unfolded row restarts flush left, where it reads as another
    /// answer line — the defect U6 fixed for tool results, still live for reasoning. Reasoning
    /// folds rather than truncates: the expanded block exists to show the reasoning whole, so the
    /// text survives across the rows and no `… +N chars` tail is drawn.
    #[test]
    fn a_long_thought_folds_under_its_lead_in_and_is_never_truncated() {
        fn text(line: &Line<'static>) -> String {
            line.spans.iter().map(|s| s.content.to_string()).collect()
        }
        let theme = Theme::dark();
        let reasoning = "w".repeat(300);
        let rows = thinking_lines(&reasoning, false, &theme, None);
        let drawn: Vec<String> = rows.iter().map(text).collect();

        assert!(
            drawn.len() > 1,
            "a 300-char thought must fold, not stripe the pane: {drawn:?}"
        );
        assert!(
            drawn[0].starts_with(THINKING_PREFIX),
            "the first row keeps the lead-in: {drawn:?}"
        );
        for row in drawn.iter().skip(1) {
            assert!(
                row.starts_with(THINKING_CONT),
                "a fold lands under the `⋯`, never at column 0: {drawn:?}"
            );
        }
        // No text is dropped: the indent sits *between* the chunks, so count the content rather
        // than looking for the run contiguously.
        let kept = drawn
            .iter()
            .map(|row| row.matches('w').count())
            .sum::<usize>();
        assert_eq!(
            kept, 300,
            "reasoning folds, it does not truncate: {drawn:?}"
        );
        assert!(
            !drawn.iter().any(|row| row.contains('\u{2026}')),
            "no `… +N chars` tail belongs on reasoning: {drawn:?}"
        );

        // The counter-promise: a thought that fits is still one row.
        assert_eq!(
            thinking_lines("short", false, &theme, None).len(),
            1,
            "a short thought must not be folded"
        );
    }

    /// #343: OSC 52's payload is standard Base64 — the RFC 4648 vectors, both pad widths.
    #[test]
    fn base64_encode_matches_the_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foob"), "Zm9vYg==");
        assert_eq!(base64_encode(b"fooba"), "Zm9vYmE=");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    /// #343/#351: a screen-wrapped line is copied as ONE line, a wrap at whitespace keeps its word
    /// separator, and the endpoints name content — `(line, wrap, column)` — not screen rows.
    #[test]
    fn join_rows_joins_a_soft_wrap_and_trims_padding() {
        fn row(line: usize, wrap: u16, text: &str, width: usize) -> SelectionRow {
            let mut cells: Vec<char> = text.chars().collect();
            cells.resize(width, ' ');
            SelectionRow {
                line,
                wrap,
                cells,
                continuation: wrap > 0,
                fold: FoldKind::Line,
            }
        }
        /// A row the answer renderer folded out of the line above it (#295/U8): it carries the
        /// reply's 2-cell gutter, and the copy must drop that gutter. `kind` is the break that
        /// produced it — see [`FoldKind`] for what each restores (#584).
        fn folded(line: usize, text: &str, width: usize, kind: FoldKind) -> SelectionRow {
            let mut cells: Vec<char> = format!("{JACK_GUTTER}{text}").chars().collect();
            cells.resize(width, ' ');
            SelectionRow {
                line,
                wrap: 0,
                cells,
                continuation: false,
                fold: kind,
            }
        }
        let point = |line: usize, wrap: u16, col: u16| SelectionPoint { line, wrap, col };
        let rows = vec![
            row(0, 0, "\u{2502} ALPHABET", 10), // text runs to the right edge -> mid-word
            row(0, 1, "GAMMA", 10),
            row(1, 0, "next", 10),
        ];
        // Select "ALPHABETGAMMA" alone: the wrap does not become a newline.
        let one = join_rows(&rows, &point(0, 0, 2), &point(0, 1, 4));
        assert_eq!(one, "ALPHABETGAMMA");
        // A vertical selection keeps a newline between logical lines; nothing outside the view.
        let all = join_rows(&rows, &point(0, 0, 0), &point(1, 0, 3));
        assert_eq!(all, "\u{2502} ALPHABETGAMMA\nnext");
        // A row whose text stops early broke at whitespace: the separator is restored.
        let words = vec![row(0, 0, "foo", 10), row(0, 1, "bar", 10)];
        let joined = join_rows(&words, &point(0, 0, 0), &point(0, 1, 2));
        assert_eq!(joined, "foo bar");

        // #295/U8: a HARD fold — the budget split a token with no whitespace in it. The copy drops
        // the repeated gutter (renderer chrome, not reply text) and joins with NO separator:
        // restoring a space here would corrupt the token, and omitting one is what keeps a long
        // machine token ONE line through OSC 52 (#343, `gate63`).
        let hard_rows = vec![
            row(0, 0, "\u{2502} COPYTOKEN", 20),
            folded(1, "QQQQQQQQ", 20, FoldKind::Hard),
            folded(2, "QQQQ", 20, FoldKind::Hard),
        ];
        let token = join_rows(&hard_rows, &point(0, 0, 2), &point(2, 0, 5));
        assert_eq!(
            token, "COPYTOKENQQQQQQQQQQQQ",
            "a hard-folded answer must copy as ONE line with no gutter and no inserted space"
        );
        // A hard fold is NOT a soft wrap: even though this row's text stops well short of the
        // pane's edge, no space is restored at the join (that rule belongs to `continuation` rows).
        assert!(
            !token.contains('\n') && !token.contains('\u{2502}'),
            "no newline and no gutter may survive a folded answer: {token:?}"
        );

        // #584: a WORD fold — the break landed on a run of whitespace, which the renderer consumed.
        // The copy restores EXACTLY ONE space, whatever the rows' right edges look like. Getting
        // this wrong is what would weld `column zero.` onto `ing` on a drag-select.
        let word_rows = vec![
            row(0, 0, "\u{2502} rather than restart", 24),
            folded(1, "ing at column zero.", 24, FoldKind::Word),
            folded(2, "and one more row", 24, FoldKind::Word),
        ];
        // `(2, 0, 17)` names the last glyph of `row`: the gutter takes columns 0-1 and the 15-char
        // row then occupies 2..=17 — the endpoint is a content column, not a screen offset (#351).
        let sentence = join_rows(&word_rows, &point(0, 0, 2), &point(2, 0, 17));
        assert_eq!(
            sentence, "rather than restart ing at column zero. and one more row",
            "each word-fold break must restore exactly one space"
        );
        assert!(
            !sentence.contains('\u{2502}'),
            "the repeated gutter stays renderer chrome on a word fold too: {sentence:?}"
        );
        // One space, not a run: the restored separator is the single cell the operator read, even
        // where the fold consumed a longer whitespace run.
        assert!(
            !sentence.contains("  "),
            "a word fold must restore ONE space, never a run: {sentence:?}"
        );
    }

    /// #351: the auto-scroll speed grows with how far past the pane edge the drag has reached — a
    /// row at the boundary, more the further out — and is capped, so a pointer parked far outside
    /// the pane cannot jump the whole transcript in one event.
    #[test]
    fn edge_scroll_speed_grows_with_distance_past_the_edge() {
        // Distance counts from the FIRST row past the edge, not from the edge row itself: a drag
        // that has only just left the pane must still creep at one row per event.
        assert_eq!(
            edge_distance(true, 10, 20, 9),
            0,
            "first row past the top edge"
        );
        assert_eq!(edge_distance(true, 10, 20, 8), 1);
        assert_eq!(
            edge_distance(false, 10, 20, 21),
            0,
            "first row past the bottom"
        );
        assert_eq!(edge_distance(false, 10, 20, 22), 1);

        assert_eq!(edge_scroll_step(0), 1, "the boundary scrolls a single row");
        // Grows with the overshoot, while below the cap.
        let mut prev = edge_scroll_step(0);
        for d in 1..=4u16 {
            let step = edge_scroll_step(d);
            assert!(
                step > prev,
                "step must grow at distance {d}: {step} vs {prev}"
            );
            prev = step;
        }
        // Never shrinks as the drag goes further out, and never exceeds the cap.
        const CAP: isize = 10;
        for d in 0..1000u16 {
            assert!(
                edge_scroll_step(d + 1) >= edge_scroll_step(d),
                "step must not shrink at distance {d}"
            );
            assert!(
                edge_scroll_step(d) <= CAP,
                "step must stay capped at distance {d}"
            );
        }
        assert_eq!(edge_scroll_step(9), CAP, "cap reached a few rows out");
        assert_eq!(
            edge_scroll_step(u16::MAX),
            CAP,
            "a far-flung pointer is capped"
        );
    }

    /// #351: the selection names transcript content, so scrolling the view does not change what is
    /// selected — the copy is byte-identical before and after, and rows the view no longer draws
    /// are still part of it.
    #[test]
    fn selection_survives_a_scroll_and_copies_from_the_transcript() {
        let ui = TuiUi::new(TestBackend::new(40, 12));
        for n in 0..40 {
            ui.push_line(format!("ROW_{n:02}"));
        }
        ui.draw();
        let area = ui
            .selection_view
            .lock()
            .unwrap()
            .as_ref()
            .expect("the transcript pane must be drawn")
            .area;
        let bottom = area.y + area.height - 1;
        // The live tail shows the last `area.height` one-row lines, so the top visible line is
        // derived rather than assumed (the 40x12 frame leaves a 7-row pane, not 8).
        let top_line = 40 - area.height as usize;
        // Drag from the pane's bottom-right (the live tail) up to its top-left: both endpoints
        // then sit on the first or last cell of their row, so the copy takes those rows whole.
        ui.on_mouse(MouseHint::Down(area.x + area.width - 1, bottom));
        ui.on_mouse(MouseHint::Drag(area.x, area.y));
        let before = ui
            .selection
            .lock()
            .unwrap()
            .expect("a drag must open a selection");
        let text_before = ui.selection_text(before);
        let top = format!("ROW_{top_line:02}");
        assert!(
            text_before.contains(&top) && text_before.contains("ROW_39"),
            "the drag must select the visible span: {text_before:?}"
        );
        // Scroll ten rows away from the tail: the endpoints must still name the same text.
        for _ in 0..10 {
            ui.scroll_up(1);
        }
        let after = ui
            .selection
            .lock()
            .unwrap()
            .expect("scrolling must not drop the selection");
        assert_eq!(
            (after.anchor, after.focus),
            (before.anchor, before.focus),
            "a scroll moved the selection off its text"
        );
        assert_eq!(
            ui.selection_text(after),
            text_before,
            "the copied text changed when the view scrolled under a fixed selection"
        );
    }

    #[tokio::test]
    async fn a_fresh_renderer_paints_an_initial_frame() {
        // Liveness: a newly-constructed TuiUi must render the *composer prompt* (`❯`) before any
        // event — the exact needle `is_live()` looks for. A bordered-but-empty box is NOT alive.
        let ui = TuiUi::new(TestBackend::new(40, 8));
        let text = frame(&ui);
        assert!(
            text.contains('\u{276f}'),
            "the composer prompt `❯` must be drawn: {text:?}"
        );
        // #295/U5: the transcript is frameless and carries no title, so the old `contains("jack")`
        // probe for the border row is gone with the border. What a fresh frame must still draw is
        // the composer's own rule (#200), and it must NOT re-grow the `jack────…` titled rule.
        assert!(
            text.contains('\u{2500}'),
            "the composer rule must be drawn: {text:?}"
        );
        assert!(
            !text.contains("jack\u{2500}"),
            "the removed transcript title must not return: {text:?}"
        );
        // #145: no feature is advertised before it exists. `? for shortcuts` and `/effort` were
        // drawn with no dispatch behind them; a fresh frame must not name either.
        assert!(
            !text.contains("? for shortcuts") && !text.contains("/effort"),
            "the footer must not advertise absent features: {text:?}"
        );
    }

    /// #295/U5: the header must never fuse into a rule.
    ///
    /// The anti-fusion assertion beside `a_fresh_renderer_paints_an_initial_frame` holds on a frame
    /// whose header was **never set** — `TuiUi::new` leaves `header` empty and only
    /// [`TuiUi::set_header`] fills it — so it passed vacuously and could never have caught the
    /// regression it names. This test sets a real header first: that row must be drawn (the
    /// precondition the old pin lacked), it must carry no rule glyph, and the row directly beneath
    /// it must not be a bare rule. The `jack────…` shape the issue measured was the transcript's
    /// top border **titled** with the header; #295/U5 removed the border, so nothing may re-grow in
    /// its place — the composer already draws a rule above and below itself (#200), and a third
    /// here would stack two.
    #[test]
    fn a_populated_header_never_fuses_into_a_rule() {
        let ui = TuiUi::new(TestBackend::new(60, 20));
        // A session with content: this is the shape the issue measured (`jack──────…` was the
        // transcript's top border, titled with the header), and it also clears the startup banner
        // so the header sits at the top of the frame.
        ui.push_line("hello-transcript");
        ui.set_header("jack \u{b7} test-model \u{b7} ~/w \u{b7} main");
        let text = frame(&ui);
        // The precondition that makes the assertions below mean anything: both rows really drew.
        // Without it this is the same vacuous pass the old pin was.
        assert!(
            text.contains("test-model") && text.contains("hello-transcript"),
            "header and transcript must both be drawn to witness the layout: {text:?}"
        );
        assert!(
            !text.contains("jack\u{2500}"),
            "the header must not fuse into a rule: {text:?}"
        );
        let rows: Vec<&str> = text.lines().collect();
        let header_at = rows
            .iter()
            .position(|r| r.contains("test-model"))
            .expect("the drawn header row must be locatable by its own text");
        assert!(
            !rows[header_at].contains('\u{2500}'),
            "the header row must carry no rule glyph: {:?}",
            rows[header_at]
        );
        // Nothing may sit between the header and the transcript except the pane's own blank band.
        // A rule here would be the removed top border returning — the composer already draws one
        // above and below itself (#200), so a third would stack two.
        //
        // Deliberately "not a rule" rather than "the content": #472 bottom-anchors a conversation
        // shorter than its chunk, so a one-line session is padded DOWN to touch the activity pane
        // and the rows directly under the header are legitimately blank. Asserting the content sat
        // at `header_at + 1` would pin that padding, not U5.
        if let Some(below) = rows.get(header_at + 1) {
            let trimmed = below.trim();
            let is_rule = !trimmed.is_empty() && trimmed.chars().all(|c| c == '\u{2500}');
            assert!(
                !is_rule,
                "a rule must not sit between the header and the transcript: {below:?}"
            );
        }
    }

    /// T-44: the full-screen transcript view is a **render mode**, not a second terminal —
    /// toggling swaps the frame (the prompt chrome is replaced by the transcript view's title) and
    /// toggling again restores the prompt screen. This is the renderer-level pin; the END-TO-END
    /// keypress wiring is `crates/jack-cli/tests/tui_pty.rs::gate45`.
    #[test]
    fn toggling_the_transcript_screen_swaps_the_frame() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.push_line("hello-transcript");
        let prompt = frame(&ui);
        assert!(
            prompt.contains('\u{276f}'),
            "prompt screen shows the composer: {prompt:?}"
        );
        assert!(!ui.transcript_screen(), "the prompt screen is the default");
        // The close hint is now built from the live binding, so absence is asserted on the hint
        // rather than on a hard-coded key — the fixture line `hello-transcript` would match a bare
        // `transcript` substring and make this pass for the wrong reason.
        assert!(
            !prompt.contains("to close"),
            "no transcript title on the prompt screen: {prompt:?}"
        );

        ui.toggle_transcript_screen();
        assert!(ui.transcript_screen(), "the toggle turns the view on");
        let view = frame(&ui);
        assert!(
            view.contains("^O to close"),
            "the transcript view titles the frame with the live key: {view:?}"
        );
        assert!(
            view.contains("hello-transcript"),
            "the transcript content is shown: {view:?}"
        );
        assert!(
            !view.contains('\u{276f}'),
            "the composer is hidden in the transcript view: {view:?}"
        );

        ui.toggle_transcript_screen();
        assert!(
            !ui.transcript_screen(),
            "the toggle turns the view back off"
        );
        assert!(
            !frame(&ui).contains("to close"),
            "toggling back restores the prompt screen"
        );
    }

    /// T-50: both full-frame overlays name their close key from the LIVE table, as the footer's
    /// `expand` hint and the task/background panels already do. A rebound action is renamed under
    /// its new key — the overlays used to hard-code `ctrl+o` / `ctrl+g`, so a rebind left a dead
    /// key on the one screen an operator is trapped in until they find the real one — and an
    /// unbound one drops the hint rather than promising a key that does nothing.
    #[tokio::test]
    async fn both_overlay_close_hints_follow_the_live_binding() {
        let ui = TuiUi::new(TestBackend::new(80, 20));
        let mut rebound = crate::keymap::Keymap::defaults();
        rebound.bind_composer(
            ComposerKey::ToggleTranscript,
            Key::parse("ctrl+n").expect("ctrl+n"),
        );
        rebound.bind_composer(
            ComposerKey::ToggleCardPager,
            Key::parse("ctrl+y").expect("ctrl+y"),
        );
        ui.set_keymap(rebound);

        // The transcript overlay.
        ui.push_line("hello-transcript");
        ui.toggle_transcript_screen();
        let view = frame(&ui);
        assert!(
            view.contains("transcript \u{b7} ^N to close"),
            "the transcript title must name the LIVE binding (T-50): {view:?}"
        );
        assert!(
            !view.contains("^O to close"),
            "the old key must not be advertised after a rebind: {view:?}"
        );
        ui.toggle_transcript_screen();

        // The card pager, over a finished call so there is a card to expand.
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "pager1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "seq 1 40"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "pager1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "PAGER_OUT_01\nPAGER_OUT_02\n".into(),
                data: None,
            },
        })
        .await;
        ui.toggle_card_pager();
        assert!(ui.card_pager_open(), "the pager did not open");
        let text = frame(&ui);
        assert!(
            text.contains("\u{b7} ^Y to close"),
            "the pager title must name the LIVE binding (T-50): {text:?}"
        );
        assert!(
            !text.contains("^G to close"),
            "the old pager key must not be advertised after a rebind: {text:?}"
        );

        // Unbound: no close hint at all, rather than a key that cannot close the view.
        let mut unbound = crate::keymap::Keymap::defaults();
        unbound.unbind_composer(ComposerKey::ToggleTranscript);
        unbound.unbind_composer(ComposerKey::ToggleCardPager);
        ui.set_keymap(unbound);
        let text = frame(&ui);
        assert!(
            !text.contains("to close"),
            "an unbound close key must drop the hint, not name a dead key (T-50): {text:?}"
        );
    }

    /// #319 snapshot: a running tool card. It owns a tinted, framed pane above the input with a
    /// **fixed** tail — eight lines arrive, the last four are on screen, and the first four have
    /// scrolled out in place instead of pushing the conversation up.
    #[tokio::test]
    async fn a_running_tool_card_shows_a_fixed_tail_that_scrolls_in_place() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "card1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "cargo test -p jack-core"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallStarted {
            call_id: "card1".into(),
        })
        .await;
        for n in 1..=8 {
            ui.emit(UiEvent::ToolOutputDelta {
                call_id: "card1".into(),
                chunk: format!("CARD_LINE_{n}\n"),
            })
            .await;
        }
        let text = frame(&ui);
        assert!(
            text.contains("$ cargo test -p jack-core"),
            "the card header is the command line: \n{text}"
        );
        assert!(
            text.contains('\u{256d}') && text.contains('\u{2570}'),
            "the card carries its thin frame: \n{text}"
        );
        // The command and the output are separate SECTIONS (#832): a labelled divider stands
        // between them, so the operator can see where the command stops.
        let rows: Vec<&str> = text.lines().collect();
        let divider = rows
            .iter()
            .position(|row| row.contains("\u{2500}\u{2500} output "))
            .unwrap_or_else(|| panic!("the output divider is drawn: \n{text}"));
        let first_tail = rows
            .iter()
            .position(|row| row.contains("CARD_LINE_5"))
            .expect("the newest tail line is on screen");
        assert!(
            divider < first_tail,
            "the divider sits above the output it opens: \n{text}"
        );
        for n in 5..=8 {
            assert!(
                text.contains(&format!("CARD_LINE_{n}")),
                "the newest four tail lines are on screen (missing {n}): \n{text}"
            );
        }
        for n in 1..=4 {
            assert!(
                !text.contains(&format!("CARD_LINE_{n}")),
                "an older line must scroll out of the fixed tail (found {n}): \n{text}"
            );
        }
        // Exactly one card height: the frame's top and bottom rules each appear once.
        assert_eq!(
            text.matches('\u{256d}').count(),
            1,
            "one running card, one frame: \n{text}"
        );
        assert_eq!(
            text.matches('\u{2570}').count(),
            1,
            "the tail never grows the card: \n{text}"
        );
    }

    /// #832: the running-command box keeps the command's LINE BREAKS and folds a long line inside
    /// the box, instead of flattening everything into one row that joins the words together.
    ///
    /// The operator's report is the fixture: a three-line heredoc-ish deployment command whose
    /// flattened form reads as a DIFFERENT command (`.../data/isiran` + `rm -f` renders
    /// `/data/isiranrm -f`). Rendered at both 80 and 160 columns, because the defect was a single
    /// row clipped at the pane edge, and a wide pane must not be the only one that works.
    #[tokio::test]
    async fn a_multiline_heredoc_command_keeps_its_breaks_inside_the_box() {
        // The operator's own report, plus the shape they were writing: a heredoc. Flattened, the
        // first two lines read as one command (`.../data/isiran` + `rm -f` becoming the bogus
        // `/data/isiranrm -f`), which is the whole defect.
        const CMD: &str = "H=build-host-1\n\
            timeout 120 ssh -o BatchMode=yes isiran-builder \\\n\
            'cd /data/isiran && rm -f state/stop; rm -rf state/claims state/active'\n\
            cat > /tmp/notes.md <<'EOF'\n\
            # deploy notes\n\
            stop=1 claims=0\n\
            EOF";
        for width in [80u16, 160] {
            let ui = TuiUi::new(TestBackend::new(width, 20));
            ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
            ui.emit(UiEvent::ToolCallRequested {
                turn: 1,
                call_id: "multi".into(),
                name: "Bash".into(),
                input: serde_json::json!({ "command": CMD }),
            })
            .await;
            let text = frame(&ui);
            // Each line that survives the row cap must START its own row: on one flattened row the
            // first would run into the second with no separator at all.
            for line in ["H=build-host-1", "timeout 120 ssh", "cd /data/isiran"] {
                assert!(
                    text.lines().any(|row| row.contains(line)),
                    "the command line {line:?} lost its own row at {width} cols: \n{text}"
                );
            }
            // Seven lines overrun the cap, so the rest is CAPPED and said so — not silently cut.
            assert!(
                text.contains("\u{2026} +"),
                "the heredoc overflows the cap and is marked at {width} cols: \n{text}"
            );
            // The box still frames the card.
            assert!(
                text.contains('\u{256d}') && text.contains('\u{2570}'),
                "the card keeps its frame at {width} cols: \n{text}"
            );
        }
    }

    /// #832: a single 300-character line folds rather than being guillotined at the pane edge, and
    /// the box shows the `ctrl+o` hint so the operator can reach the whole command.
    #[tokio::test]
    async fn a_very_long_command_wraps_and_caps_with_a_marker() {
        let long = format!("echo {}", "A".repeat(296));
        for width in [80u16, 160] {
            let ui = TuiUi::new(TestBackend::new(width, 20));
            ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
            ui.emit(UiEvent::ToolCallRequested {
                turn: 1,
                call_id: "long".into(),
                name: "Bash".into(),
                input: serde_json::json!({ "command": long }),
            })
            .await;
            let text = frame(&ui);
            // The line is on screen and its tail is reachable by a STATED means: the hint row.
            assert!(
                text.contains("AAAA"),
                "the long command is readable at {width} cols: \n{text}"
            );
            let label = ui
                .keymap
                .lock()
                .unwrap()
                .composer_binding(crate::keymap::ComposerKey::ToggleTranscript)
                .map(|k| k.label())
                .expect("expand is bound by default");
            assert!(
                text.contains(&format!("{label} shows the whole command")),
                "the box states how to see all of it ({label:?}) at {width} cols: \n{text}"
            );
            // It folded onto more than one row, so the card is taller than the old fixed one.
            assert!(
                text.matches("\u{2502} ").count() > 2,
                "the long command folded instead of clipping at {width} cols: \n{text}"
            );
        }
    }

    /// #832: the row cap names the live expand key, so the hidden command is discoverable — and a
    /// rebound key is advertised under its new name (T-50), not a hard-coded `ctrl+o`.
    #[tokio::test]
    async fn an_overlong_command_caps_with_a_marker_naming_the_live_key() {
        // Seven short lines, more than CARD_CMD_MAX, so the cap must fire.
        let cmd: Vec<String> = (1..=7).map(|n| format!("echo LINE_{n}")).collect();
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "cap".into(),
            name: "Bash".into(),
            input: serde_json::json!({ "command": cmd.join("\n") }),
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("\u{2026} +"),
            "an over-long command is capped, never silently cut: \n{text}"
        );
        // The marker names the LIVE binding (T-50), so it follows a rebind instead of hard-coding
        // one chord. Read the same table the renderer does rather than assume `^O`.
        let label = ui
            .keymap
            .lock()
            .unwrap()
            .composer_binding(crate::keymap::ComposerKey::ToggleTranscript)
            .map(|k| k.label())
            .expect("expand is bound by default");
        assert!(
            text.contains(&format!("({label})")),
            "the cap names the live expand key {label:?}: \n{text}"
        );
    }

    /// #293 (T-07): a tool call has an explicit **in-flight** tier between `ToolCallRequested` and
    /// `ToolCallFinished`, and the header commits exactly once.
    ///
    /// Before this, the call's header was drawn only in the pinned activity pane while it ran and
    /// reached the transcript only on a finish — so a turn cancelled mid-call dropped the one row
    /// that says what Jack was doing. The three phases below are asserted against the **committed
    /// transcript**, not the frame, because that is the distinction the row is about: `frame` holds
    /// both tiers at once and could never tell them apart.
    #[tokio::test]
    async fn a_tool_call_is_in_flight_then_commits_exactly_once_and_flushes_when_interrupted() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "live1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "cargo test --workspace"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallStarted {
            call_id: "live1".into(),
        })
        .await;

        // (a) In flight: the call is live in the pane and absent from the committed transcript.
        let running = frame(&ui);
        assert!(
            running.contains("cargo test --workspace"),
            "the in-flight call is drawn while it runs: \n{running}"
        );
        let committed = main_transcript_text(&ui);
        assert!(
            !committed.contains("cargo test --workspace"),
            "an in-flight call's header must NOT be committed before it finishes: {committed:?}"
        );

        // (b) Finished: exactly one committed header, no live card left behind, and the result
        // rows retained where the #319/#358 contract keeps them — the expand pager, not the chat
        // pane. The collapsed run deliberately draws the header alone (a success adds no preview),
        // so asserting the body text in the transcript would be asserting the wrong contract.
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "live1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "RESULT_293\n".into(),
                data: None,
            },
        })
        .await;
        let committed = main_transcript_text(&ui);
        assert_eq!(
            committed.matches("cargo test --workspace").count(),
            1,
            "the finished call commits its header exactly once: {committed:?}"
        );
        let kept = ui.finished_cards.lock().unwrap().get("live1").cloned();
        let kept = kept.expect("a finished call keeps its pager, so its output is one key away");
        assert!(
            kept.lines.iter().any(|line| line.contains("RESULT_293")),
            "the result rows survive the collapse in the pager: {:?}",
            kept.lines
        );
        assert!(
            ui.tool_cards.lock().unwrap().is_empty(),
            "no live card survives the finish — the in-flight tier is empty again"
        );

        // (c) Interrupted: a turn that ends with the call still open flushes it, so the header —
        // the only record of what was running — is committed rather than lost.
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "live2".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "sleep 999"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallStarted {
            call_id: "live2".into(),
        })
        .await;
        assert!(
            ui.tool_in_flight(),
            "the second call is in flight before the turn ends"
        );
        ui.emit(UiEvent::TurnFinished {
            turn: 1,
            stop_reason: crate::StopReason::Interrupted,
            detail: None,
        })
        .await;
        let committed = main_transcript_text(&ui);
        assert!(
            committed.contains("sleep 999"),
            "an interrupted call's header is flushed into the transcript: {committed:?}"
        );
        assert!(
            committed.contains("\u{25cc} interrupted"),
            "the flushed row says the call was interrupted rather than claiming an outcome: \
             {committed:?}"
        );
        assert_eq!(
            committed.matches("sleep 999").count(),
            1,
            "the flush commits the header exactly once: {committed:?}"
        );
        assert!(
            !ui.tool_in_flight(),
            "the turn end also clears the in-flight counter"
        );
    }

    /// #319: the tail folds at the pane width instead of being clipped by it, and the fold is
    /// bounded — one over-long line keeps its own tail, marked `…` at the front, inside a frame
    /// that is still closed.
    #[tokio::test]
    async fn a_long_output_line_folds_inside_the_card_frame() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "wide".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "cat wide.txt"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallStarted {
            call_id: "wide".into(),
        })
        .await;
        ui.emit(UiEvent::ToolOutputDelta {
            call_id: "wide".into(),
            chunk: format!("{}\n", "X".repeat(400)),
        })
        .await;
        let text = frame(&ui);
        assert_eq!(
            text.matches('\u{256d}').count(),
            1,
            "the fold keeps the frame closed: \n{text}"
        );
        assert_eq!(
            text.matches('\u{2570}').count(),
            1,
            "the fold keeps the frame closed: \n{text}"
        );
        assert!(
            text.lines().all(|l| l.chars().count() <= 80),
            "no rendered row may exceed the pane width: \n{text}"
        );
        assert!(
            text.contains('\u{2026}'),
            "a row cut at the front says so: \n{text}"
        );
        assert!(
            !text.lines().any(|l| l.contains(&"X".repeat(78))),
            "the tail wraps rather than running off the edge: \n{text}"
        );
    }

    /// #319: two calls in flight share a 12-row pane. No half-frame is ever drawn, and a second
    /// call is never invisible — at worst it degrades to its one-line call header.
    ///
    /// #832: the tail no longer pads over empty output, so these two small cards (one line each)
    /// now BOTH fit in full where the padded fixed height had to drop the older to its header.
    /// The blocking property is unchanged: frames open and close in equal number, and neither call
    /// is hidden. What the cap still forces is covered by the older card staying reachable.
    ///
    /// The frame is tall on purpose. The pane's budget below is `ACTIVITY_MAX`, and on a 24-row
    /// window the SPLASH takes rows the pane would otherwise get, so the pane was never handed the
    /// 12 it caps at and the second card's closing rule fell off the bottom (#832 — the divider
    /// costs a row, which made an already-wrong assumption fail). Sized so `ACTIVITY_MAX`, not the
    /// window, is what these assertions exercise.
    #[tokio::test]
    async fn two_live_cards_never_split_a_frame_or_hide_a_call() {
        let ui = TuiUi::new(TestBackend::new(80, 40));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        for (call, command) in [("c1", "sleep 30"), ("c2", "make -j2")] {
            ui.emit(UiEvent::ToolCallRequested {
                turn: 1,
                call_id: call.into(),
                name: "Bash".into(),
                input: serde_json::json!({"command": command}),
            })
            .await;
            ui.emit(UiEvent::ToolCallStarted {
                call_id: call.into(),
            })
            .await;
            ui.emit(UiEvent::ToolOutputDelta {
                call_id: call.into(),
                chunk: "still running\n".into(),
            })
            .await;
        }
        let text = frame(&ui);
        assert!(
            text.contains("$ sleep 30"),
            "an older in-flight call keeps its header: \n{text}"
        );
        assert!(
            text.contains("$ make -j2"),
            "the newest call keeps its card: \n{text}"
        );
        assert_eq!(
            text.matches('\u{256d}').count(),
            text.matches('\u{2570}').count(),
            "every frame that opens also closes: \n{text}"
        );
        assert_eq!(
            text.matches('\u{256d}').count(),
            2,
            "both small cards fit the capped pane once the tail stops padding (#832): \n{text}"
        );
        assert!(
            text.matches('\u{256d}').count() == 2 && text.matches('\u{2570}').count() == 2,
            "the divider row still fits the pane (ACTIVITY_MAX = {ACTIVITY_MAX}), so neither \
             card is clipped: \n{text}"
        );
        // The padding that used to fill a card with blank rows is gone: with one line of output a
        // card is command row, the `output` divider, that output row, then its closing rule —
        // with no blank rows anywhere (#832). The divider is the one added row.
        for (command, output) in [
            ("$ sleep 30", "still running"),
            ("$ make -j2", "still running"),
        ] {
            let rows: Vec<&str> = text.lines().collect();
            let at = rows
                .iter()
                .position(|row| row.contains(command))
                .unwrap_or_else(|| panic!("{command} is on screen: \n{text}"));
            assert!(
                rows[at + 1].contains("output") && rows[at + 1].contains('\u{251c}'),
                "the divider separates {command} from its output: \n{text}"
            );
            assert!(
                rows[at + 2].contains(output),
                "the output sits under the divider, with no blank padding row: \n{text}"
            );
            assert!(
                rows[at + 3].contains('\u{2570}'),
                "the card closes right under its output: \n{text}"
            );
        }
    }

    /// #358 done-when (a): a turn of calls **with reasoning between them** is still ONE summary
    /// row. A committed thought used to end adjacency, so eight calls drew eight rows; the run now
    /// absorbs the thoughts, and expanding it draws them back in their own place.
    #[tokio::test]
    async fn thinking_between_calls_does_not_split_the_run() {
        let ui = TuiUi::new(TestBackend::new(100, 40));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // Reasoning BEFORE the first call is the same run's reasoning: folding only the
        // between-call blocks leaves this one as a stray pill above the summary (#358).
        ui.emit(UiEvent::ThinkingDelta {
            turn: 1,
            text: "PONDERED_FIRST\n".into(),
        })
        .await;
        ui.emit(UiEvent::ThinkingDone { turn: 1 }).await;
        for n in 1..=3 {
            let call = format!("mt{n}");
            ui.emit(UiEvent::ToolCallRequested {
                turn: 1,
                call_id: call.clone(),
                name: "Bash".into(),
                input: serde_json::json!({"command": format!("echo THOUGHT_CALL_{n}")}),
            })
            .await;
            ui.emit(UiEvent::ToolCallFinished {
                call_id: call,
                outcome: crate::ToolOutcome::Ok {
                    content: "THOUGHT_OUT\n".into(),
                    data: None,
                },
            })
            .await;
            if n < 3 {
                ui.emit(UiEvent::ThinkingDelta {
                    turn: 1,
                    text: "PONDERED_BETWEEN\n".into(),
                })
                .await;
                ui.emit(UiEvent::ThinkingDone { turn: 1 }).await;
            }
        }
        let text = frame(&ui);
        assert_eq!(
            text.matches("3 commands").count(),
            1,
            "reasoning between calls must NOT split the run (#358): \n{text}"
        );
        assert!(
            !text.contains("echo THOUGHT_CALL_1") && !text.contains("echo THOUGHT_CALL_3"),
            "the collapsed run hides its per-call headers: \n{text}"
        );
        assert!(
            !text.contains("PONDERED_BETWEEN") && !text.contains("PONDERED_FIRST"),
            "absorbed reasoning is hidden while the run is collapsed: \n{text}"
        );
        assert_eq!(
            text.matches("\u{25b8} thought").count(),
            0,
            "no thought pill survives outside the run, not even a leading one: \n{text}"
        );
        {
            let runs = ui.tool_runs.lock().unwrap();
            assert_eq!(runs.len(), 1, "one run, not one per thought: {runs:?}");
            assert_eq!(runs[0].members.len(), 3);
            assert_eq!(
                runs[0].members[0].pre.len(),
                1,
                "the thought before the first call leads the run"
            );
            assert_eq!(
                runs[0].members[1].pre.len(),
                1,
                "each thought lands on the call it preceded"
            );
        }
        assert!(
            ui.thinking_blocks.lock().unwrap().is_empty(),
            "absorbed thoughts leave the standalone block table (no double draw)"
        );
        // Expanding the run draws the reasoning back between the calls. The inline view is the
        // summary plus result rows by contract (#358), so it carries the absorbed reasoning and
        // never the per-call headers; the headers are asserted in the `ctrl+o` full view below.
        assert!(ui.toggle_block(BlockRef::Run(0)));
        let expanded = frame(&ui);
        assert!(
            expanded.contains("PONDERED_FIRST") && expanded.contains("PONDERED_BETWEEN"),
            "the inline expansion draws the absorbed reasoning as text: \n{expanded}"
        );
        assert_eq!(
            expanded.matches("\u{25b8} thought").count(),
            0,
            "an expanded run shows the reasoning itself, never its pill (#358): \n{expanded}"
        );
        ui.toggle_transcript_screen();
        let full = frame(&ui);
        assert!(
            full.contains("echo THOUGHT_CALL_1") && full.contains("echo THOUGHT_CALL_3"),
            "the ctrl+o full view shows the calls the run absorbed: \n{full}"
        );
    }

    /// #319/#336 snapshot: a finished ok card collapses to a header line plus a `… +N lines (^O to
    /// expand)` hint; the tail is gone from the transcript, and ctrl+o's full-detail view expands it
    /// in place and collapses it again.
    #[tokio::test]
    async fn a_finished_ok_card_collapses_to_a_header_and_hint() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "ok1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "cargo test -p jack-core"}),
        })
        .await;
        ui.emit(UiEvent::ToolOutputDelta {
            call_id: "ok1".into(),
            chunk: "still-running-tail\n".into(),
        })
        .await;
        let content: String = (1..=61).map(|n| format!("passed_line_{n}\n")).collect();
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "ok1".into(),
            outcome: crate::ToolOutcome::Ok {
                content,
                data: None,
            },
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("$ cargo test -p jack-core  \u{2714} ok"),
            "the badge names the call and its verdict: \n{text}"
        );
        // #358 retired the per-row `… +N lines (^O to expand)` hint: the hidden count rides the
        // header tail and the key is advertised ONCE for the whole screen.
        assert!(
            text.contains("61 lines"),
            "the collapsed header carries how much is hidden: \n{text}"
        );
        assert!(
            !text.contains("to expand"),
            "a collapsed block no longer repeats the expand key (#358): \n{text}"
        );
        assert_eq!(
            crate::keymap::composer_hints().matches("^O expand").count(),
            1,
            "the expand key is advertised exactly once, globally: {}",
            crate::keymap::composer_hints()
        );
        assert!(
            !text.contains("still-running-tail") && !text.contains("passed_line_"),
            "the output leaves the chat pane on collapse: \n{text}"
        );
        assert!(
            !text.contains('\u{256d}'),
            "no card remains once the call finished: \n{text}"
        );
        // #336: ctrl+o's full-detail view expands every finished tool block in place...
        ui.toggle_transcript_screen();
        let expanded = frame(&ui);
        assert!(
            expanded.contains("passed_line_61"),
            "the full-detail view did not expand the call's output: \n{expanded}"
        );
        assert!(
            expanded.contains("transcript \u{b7} ^O to close"),
            "the expanded rows are the full-screen transcript view: \n{expanded}"
        );
        // ...and toggling it off re-collapses the block, without having mutated the transcript.
        ui.toggle_transcript_screen();
        let collapsed = frame(&ui);
        assert!(
            !collapsed.contains("passed_line_"),
            "closing the full-detail view did not re-collapse the output: \n{collapsed}"
        );
        assert!(
            collapsed.contains("61 lines"),
            "the collapsed hint came back: \n{collapsed}"
        );
    }

    /// #336: a FAILED tool keeps its first error lines visible when collapsed — the reason must not
    /// require an expand. The rest of the error output stays behind the hint.
    #[tokio::test]
    async fn a_failed_card_keeps_its_error_lines_visible_when_collapsed() {
        let ui = TuiUi::new(TestBackend::new(90, 20));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "fail2".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "boom"}),
        })
        .await;
        // The stderr the live sink captured; `ToolOutcome::Error` for Bash really carries only the
        // exit code, so this is the visible error evidence (#336).
        ui.emit(UiEvent::ToolOutputDelta {
            call_id: "fail2".into(),
            chunk: "FIRST_ERROR_LINE\nSECOND_ERROR_LINE\nhidden_third\n".into(),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "fail2".into(),
            outcome: crate::ToolOutcome::Error {
                message: "Exit code 7".into(),
            },
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("$ boom  \u{2718} exit 7"),
            "the failure header names the exit code: \n{text}"
        );
        assert!(
            text.contains("FIRST_ERROR_LINE") && text.contains("SECOND_ERROR_LINE"),
            "a failed tool must keep its first error lines visible when collapsed: \n{text}"
        );
        assert!(
            !text.contains("hidden_third"),
            "only the first error lines stay visible; the rest is behind the hint: \n{text}"
        );
        // #360: the remainder is now NAMED, under the preview, in the collapsed shape where the
        // truncation happens. One content line stays visible and one is hidden, so the row must
        // read `… +1 lines below`. Read from the SAME filtered stream the preview windows
        // (`card_error_hidden`) — never from the header's tail, which counts the outcome MESSAGE
        // (`Exit code 7` = 1), and never by subtracting lengths across the raw body, which would
        // count the dropped blank and `Exit code` lines as hidden.
        assert!(
            text.contains("\u{2026} +1 lines below"),
            "a failed block must name how many lines it still hides (#360): \n{text}"
        );
        // #358 still holds: the expand key is advertised once, in the footer, not per row.
        assert!(
            !text.contains("to expand"),
            "a collapsed block no longer repeats the expand key (#358): \n{text}"
        );
    }

    /// #360: a failure whose raw body is mostly padding advertises NO remainder, because nothing
    /// the preview hides is missing.
    ///
    /// This is the frame-level consequence of counting the filtered stream. The live sink keeps
    /// the blank lines and the `Exit code N` line the preview drops, so subtracting lengths across
    /// the two renders `… +4 lines below` for an output that is fully visible — a phantom
    /// remainder promising lines no expansion can reveal.
    #[tokio::test]
    async fn a_padded_failure_advertises_no_remainder() {
        let ui = TuiUi::new(TestBackend::new(90, 20));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "fail3".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "boom"}),
        })
        .await;
        // Five raw lines, one of them content: the rest is the exit-code line and blank padding.
        ui.emit(UiEvent::ToolOutputDelta {
            call_id: "fail3".into(),
            chunk: "Exit code 1\n\nONLY_CONTENT_LINE\n\n\n".into(),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "fail3".into(),
            outcome: crate::ToolOutcome::Error {
                message: "Exit code 1".into(),
            },
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("ONLY_CONTENT_LINE"),
            "the one content line stays visible: \n{text}"
        );
        assert!(
            !text.contains("lines below"),
            "padding must not be counted as hidden output (#360): \n{text}"
        );
        witness(&format!(
            "WITNESS #360: padded failure advertises no remainder: {text:?}"
        ));
    }

    /// #319 snapshot: a failed card's badge names the exit code and is drawn in the error role.
    #[tokio::test]
    async fn a_failed_card_badge_names_the_exit_code_in_red() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "fail1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "false"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "fail1".into(),
            outcome: crate::ToolOutcome::Error {
                message: "Exit code 101".into(),
            },
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("$ false  \u{2718} exit 101"),
            "a failure badge names the exit code: \n{text}"
        );
        // The only red row in the frame is the failure badge (the theme's Error hue).
        let theme = Theme::dark();
        let error = theme.resolve(Token::Error);
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let mut red_rows = 0;
        for y in 0..buf.area.height {
            let row_red = (0..buf.area.width).any(|x| buf[(x, y)].fg == error);
            if row_red {
                red_rows += 1;
            }
        }
        assert_eq!(red_rows, 1, "only the failure badge is red: \n{text}");
    }

    /// #319 snapshot: the expand pager shows the whole output, scrolls to the end, and hides the
    /// composer so chat never moves to make room.
    #[tokio::test]
    async fn the_card_pager_expands_the_full_output() {
        let ui = TuiUi::new(TestBackend::new(80, 20));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "pager1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "seq 1 40"}),
        })
        .await;
        let content: String = (1..=40).map(|n| format!("PAGER_OUT_{n:02}\n")).collect();
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "pager1".into(),
            outcome: crate::ToolOutcome::Ok {
                content,
                data: None,
            },
        })
        .await;
        assert!(!ui.card_pager_open(), "the pager starts closed");
        ui.toggle_card_pager();
        assert!(ui.card_pager_open(), "ctrl+g opens the last card");
        let text = frame(&ui);
        assert!(
            text.contains("output \u{b7} ^G to close"),
            "the pager titles itself: \n{text}"
        );
        assert!(
            text.contains("PAGER_OUT_01"),
            "the pager starts at the top of the output: \n{text}"
        );
        assert!(
            !text.contains('\u{276f}'),
            "the composer is hidden while the pager owns the frame: \n{text}"
        );
        ui.scroll(ScrollCmd::End);
        let tail = frame(&ui);
        assert!(
            tail.contains("PAGER_OUT_40"),
            "the pager scrolls to the last line: \n{tail}"
        );
        ui.toggle_card_pager();
        assert!(!ui.card_pager_open(), "the same key closes it");
    }

    /// #319 snapshot: a running sub-agent is a live tree row pinned above the input, with its child
    /// tool calls beneath it; once everything finishes the tree shrinks to one summary line.
    #[tokio::test]
    async fn the_agent_tree_shows_a_live_row_then_a_finished_row_that_stays_clickable() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // #370: the dispatch speaks under the model's tool-use id and the child under its own spawn
        // id — the two must still be ONE row, so this test uses two different ids on purpose.
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "toolu_agent1".into(),
            name: "Agent".into(),
            input: serde_json::json!({"subagent_type": "Explore", "description": "map jack-core"}),
        })
        .await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child1".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "src/agent.rs"}),
        })
        .await;
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child2".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "grep -n \"fn run\""}),
        })
        .await;
        let running = frame(&ui);
        assert!(
            running.contains("\u{21e2} agent:Explore \"map jack-core\""),
            "the tree names the agent and its task: \n{running}"
        );
        // #472: the child tree is COMPACT by default — a busy child rewrote the pane on every tool
        // call, so the raw command lines are opt-in. The row itself (name, elapsed, tools) is the
        // stable summary the operator asked for.
        assert!(
            !running.contains("\u{2514}\u{2500} $ grep -n"),
            "child tool calls are hidden until expanded: \n{running}"
        );
        assert!(
            running.contains("^P show agent commands"),
            "the collapsed tree must advertise the expand key: \n{running}"
        );
        // Expanded, the raw calls come back — and the key is read from the LIVE keymap (T-50).
        ui.toggle_agent_detail();
        let expanded = frame(&ui);
        assert!(
            expanded.contains("\u{2514}\u{2500} $ grep -n"),
            "child tool calls hang under the agent once expanded: \n{expanded}"
        );
        assert!(
            expanded.contains("^P hide agent commands"),
            "the expanded tree advertises the same key to collapse: \n{expanded}"
        );
        ui.toggle_agent_detail();
        let recollapsed = frame(&ui);
        assert!(
            !recollapsed.contains("\u{2514}\u{2500} $ grep -n"),
            "the same key collapses it again: \n{recollapsed}"
        );
        // #371: a live sub-agent's listing names the stop key, read from the LIVE keymap.
        assert!(
            running.contains("^K stop background agents"),
            "the live tree must advertise the stop key: \n{running}"
        );
        assert_eq!(
            running.matches("\u{21e2} agent:").count(),
            1,
            "one sub-agent is one row, not a dispatch row plus a spawn row (#370): \n{running}"
        );
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-1".into(),
            ok: true,
            detail: None,
        })
        .await;
        // The dispatch call also finishes (the Agent tool's report). It must not reopen or double
        // the row the child already owns.
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "toolu_agent1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "report".into(),
                data: None,
            },
        })
        .await;
        let done = frame(&ui);
        // #387: a finished agent keeps its OWN row (it stays clickable and cycleable) instead of
        // collapsing to one summary line; its child call rows still end with the run.
        assert!(
            done.contains("\u{21e2} agent:Explore \"map jack-core\""),
            "the finished agent lost its own row: \n{done}"
        );
        assert!(
            done.contains("\u{b7} 2 tools"),
            "the finished row does not carry its tool count: \n{done}"
        );
        assert!(
            !done.contains("\u{2514}\u{2500}") && !done.contains("\u{251c}\u{2500}"),
            "the child rows are gone once every agent finished: \n{done}"
        );
        assert!(
            !done.contains("stop background agents"),
            "no live agent, no stop hint — the key is not advertised when there is nothing to stop: \n{done}"
        );
        // #387: the finished row is a CLICK TARGET, so the frame recorded a hit for it.
        let hits = ui.agent_hit_rows.lock().unwrap().clone();
        assert!(
            hits.iter().any(|(_, id)| id.as_str() == "spawn-1"),
            "the finished agent row has no click hit: {hits:?}"
        );
        // #370: the tree is the CURRENT turn's liveness cue, so a finished row does not survive
        // into the next turn — that is what kept an hours-old child beside every later spawn.
        ui.emit(UiEvent::TurnStarted { turn: 2 }).await;
        let next = frame(&ui);
        assert!(
            !next.contains("\u{21e2} agent:"),
            "a finished agent row outlived its turn (#370): \n{next}"
        );
    }

    /// #472 render test: a running child's row is COMPACT and STABLE, and the raw command lines
    /// appear only on expand.
    ///
    /// The issue's acceptance is "with 2 busy children the main view changes at most once per
    /// second outside the spinner glyph, and doesn't show raw child command lines unless the user
    /// expands the panel". This pins the second half directly, and the first half by construction:
    /// the row below contributes no field that a tool call can mutate except `tools` — so a child
    /// emitting a call changes a two-digit number, not two full-width command lines.
    #[tokio::test]
    async fn a_running_child_is_one_compact_row_until_the_panel_is_expanded() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "grep -n \"fn run\""}),
        })
        .await;
        let row = frame(&ui);
        assert!(
            row.contains("\u{21e2} agent:Explore \"map jack-core\""),
            "the compact row names the agent and its brief: \n{row}"
        );
        // The elapsed figure is a whole-second clock, so the assertion names the COUNT and the
        // separators rather than a literal `0s` — a loaded runner could cross a second boundary
        // between the spawn and this read, and that is not a regression.
        assert!(
            row.contains("\u{2596} ") && row.contains("\u{b7} 1 tools"),
            "the compact row carries the spinner, elapsed and the tool count: \n{row}"
        );
        // The whole point: no raw command text anywhere in the main view.
        assert!(
            !row.contains("grep -n") && !row.contains("src/agent.rs"),
            "the main view must not draw a child's raw commands: \n{row}"
        );
        // A second call changes the count and nothing else in the row.
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child2".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "src/agent.rs"}),
        })
        .await;
        let after = frame(&ui);
        assert!(
            after.contains("\u{b7} 2 tools"),
            "the tool count is the row's only moving field: \n{after}"
        );
        assert!(
            !after.contains("grep -n") && !after.contains("src/agent.rs"),
            "a second tool call must not add raw text to the main view: \n{after}"
        );
        // Expanding is an explicit opt-in, and it brings the commands back.
        assert!(!ui.agent_detail_expanded(), "the panel starts collapsed");
        ui.toggle_agent_detail();
        assert!(ui.agent_detail_expanded(), "the key expands the panel");
        let expanded = frame(&ui);
        assert!(
            expanded.contains("$ grep -n") && expanded.contains("read src/agent.rs"),
            "expanded, the raw calls are under their agent: \n{expanded}"
        );
    }

    /// #472 / #440 frame guard: CONSECUTIVE child updates keep the diff, and the CADENCE bounds the
    /// exception.
    ///
    /// The idle erase (#440) repaints every cell so a write from outside the renderer cannot
    /// outlive a frame. But an idle lead is idle for the whole life of its children, so every
    /// child event satisfied that condition and erased — and a reader sampling the tty can catch
    /// the clear before the repaint lands, which is the issue's "one read came back completely
    /// empty". #472 answered that by never erasing on a child frame, which is exactly what reopened
    /// #440: nothing repainted a stray write for the whole run of a child.
    ///
    /// The landed bargain, asserted here in both directions:
    ///   * a burst of child frames INSIDE the cadence does not clear (the flapping fix), and
    ///   * a child frame AFTER the cadence elapsed DOES clear (the #440 guarantee, bounded in time
    ///     rather than dropped).
    #[tokio::test]
    async fn a_child_update_never_fully_clears_the_frame() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        // The lead's turn settles, so the renderer is IDLE — the exact state in the issue's
        // screenshot, where the children outlive the turn that spawned them.
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;

        // (1) INSIDE the cadence: eight child frames in a row must not clear. Pin the clock as if
        // an ordinary idle redraw had just erased, so the burst is provably inside one interval —
        // no sleep, and no dependence on how fast the loop above ran.
        ui.backdate_last_erase(Duration::ZERO);
        let before = ui.idle_erases();
        for n in 0..8 {
            ui.emit(UiEvent::AgentToolCall {
                agent_id: "spawn-1".into(),
                call_id: format!("child{n}"),
                name: "Bash".into(),
                input: serde_json::json!({"command": format!("step {n}")}),
            })
            .await;
        }
        assert_eq!(
            ui.idle_erases(),
            before,
            "a burst of consecutive child updates erased the surface — that is the flapping and \
             the intermittent blank frame (#472)"
        );

        // (2) PAST the cadence: the next child frame must clear. Without this the guard would pin
        // #472's answer and leave #440's hole open — a stray write surviving for the whole run of a
        // child.
        ui.backdate_last_erase(TuiUi::<TestBackend>::ERASE_CADENCE + Duration::from_millis(50));
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child-late".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "step late"}),
        })
        .await;
        assert!(
            ui.idle_erases() > before,
            "no child frame erased after the erase cadence elapsed: a stray write could then \
             outlive the entire run of a child (#440)"
        );

        // (3) #440 still holds for an ordinary idle redraw (not a child update): it DOES erase.
        let after_child = ui.idle_erases();
        ui.emit(UiEvent::Notice {
            level: crate::NoticeLevel::Info,
            message: "a stray write would be erased by this frame".into(),
        })
        .await;
        assert!(
            ui.idle_erases() > after_child,
            "an idle, non-child redraw must still erase the surface (#440)"
        );
    }

    /// #472: the transcript is bottom-anchored against the child panel — no blank band between
    /// them.
    ///
    /// The pane used to draw from the TOP of a `Min(1)` chunk, so a conversation shorter than the
    /// space left every unused row as a gap directly above the panel (the issue counts ~13). This
    /// asserts the pane's own rectangle ends where the panel begins, and that its first drawn row
    /// is the conversation's first line rather than the chunk's top edge.
    #[tokio::test]
    async fn the_transcript_is_anchored_to_the_child_panel_with_no_gap() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // One short line of conversation in a tall pane leaves most of the chunk unused.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "SHORT_CONVERSATION".into(),
        })
        .await;
        ui.emit(UiEvent::TurnFinished {
            turn: 1,
            stop_reason: crate::StopReason::EndTurn,
            detail: None,
        })
        .await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        let text = frame(&ui);
        let rows: Vec<&str> = text.lines().collect();
        let line_row = rows
            .iter()
            .position(|r| r.contains("SHORT_CONVERSATION"))
            .expect("the conversation must be drawn");
        let panel_row = rows
            .iter()
            .position(|r| r.contains("\u{21e2} agent:"))
            .expect("the child panel must be drawn");
        // Nothing but blank rows may sit between the last conversation line and the panel — and at
        // most ONE of them, because the committed transcript itself ends with a blank separator
        // row. Before the fix the pane drew from the top of its chunk, so this distance was the
        // whole unused chunk (the issue counts ~13); the assertion is about the band, not about
        // which exact row the separator lands on.
        let gap = rows[line_row + 1..panel_row]
            .iter()
            .filter(|r| r.trim().is_empty())
            .count();
        assert!(
            rows[line_row + 1..panel_row]
                .iter()
                .all(|r| r.trim().is_empty()),
            "a stray non-blank row sits above the panel: \n{text}"
        );
        assert!(
            gap <= 1,
            "the conversation must sit against the panel — {gap} blank rows above it: \n{text}"
        );
    }

    /// #120 crit 4: Esc on a pool child reaches the footer as **cancelled**, not `done`.
    ///
    /// A cancelled child reports `ok = true` — the stop is the operator's, and the partial
    /// findings it already gathered are real — so the verdict alone said the subtask answered.
    /// The marker rides `detail`; the control case is the same `ok = true` with no marker, which
    /// must still read `Done`.
    #[tokio::test]
    async fn an_esced_subtask_reads_cancelled_and_not_done() {
        let ui = TuiUi::new(TestBackend::new(200, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // The pool arms the wait the way `run_graph_pool` does before it spawns.
        ui.pool_wait.arm(2);
        for id in ["spawn-1", "spawn-2"] {
            let node = if id == "spawn-1" { "todo-1" } else { "todo-2" };
            ui.emit(UiEvent::AgentStarted {
                agent_id: id.into(),
                kind: "general-purpose".into(),
                label: format!("{GRAPH_SUBTASK_LABEL}{node}"),
            })
            .await;
        }

        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-1".into(),
            ok: true,
            detail: Some(crate::SUBTASK_CANCELLED_DETAIL.into()),
        })
        .await;
        // The control: an ordinary success carries no detail at all.
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-2".into(),
            ok: true,
            detail: None,
        })
        .await;

        let rows = ui.pool_wait.rows();
        let state = |id: &str| {
            rows.iter()
                .find(|row| row.id == id)
                .map(|row| row.state)
                .expect("both rows were spawned into the armed round")
        };
        assert_eq!(
            state("spawn-1"),
            crate::SubtaskState::Cancelled,
            "an Esc'd row is cancelled, not done"
        );
        assert_eq!(
            state("spawn-2"),
            crate::SubtaskState::Done,
            "a row that answered is untouched"
        );
        let text = frame(&ui);
        assert!(
            text.contains("1 cancelled, 1 done") || text.contains("1 done, 1 cancelled"),
            "the footer says one row was cancelled and one answered: \n{text}"
        );
    }

    /// #433: the dogfood wedge drew `waiting on general-purpose · 51 tools` for over two hours on a
    /// worker whose work was finished and pushed, and drew its tree row as a live `▖` row. The
    /// cause was the child's `AgentFinished` being stuck behind the §13 memory write; the fix is a
    /// settle event from the child's own loop stop. Pinned here: the footer stops naming the child
    /// as the wait and the tree drops the live mark, while the verdict itself still waits for
    /// `AgentFinished` — a settle is not a success.
    #[tokio::test]
    async fn a_settled_child_leaves_the_wait_line_and_keeps_no_verdict() {
        // Wide enough that the live row's wait segment is not elided — the assertion is about what
        // the row SAYS, not how a narrow terminal truncates it.
        let ui = TuiUi::new(TestBackend::new(200, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "implement #355".into(),
        })
        .await;
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child1".into(),
            name: "Read".into(),
            input: serde_json::json!({"file_path": "src/agent.rs"}),
        })
        .await;
        let live = frame(&ui);
        assert!(
            live.contains("waiting on Explore \u{b7} 1 tools"),
            "the live footer names the child it waits on: \n{live}"
        );
        // The live mark lives INSIDE the agent's row (the mark is the row's trailing segment, not
        // its prefix), so both mark assertions below read that one line. A whole-screen `contains`
        // cannot tell the child's mark from the turn's own `▖ Thinking…` in the status footer,
        // which stays live for as long as the turn runs.
        let live_row = live
            .lines()
            .find(|line| line.contains("agent:Explore"))
            .expect("the running child has a row");
        assert!(
            live_row.contains('\u{2596}'),
            "a running child is drawn with the live mark: {live_row}"
        );

        // The child's model loop stopped. Its §13 write has NOT returned, so no `AgentFinished`.
        ui.emit(UiEvent::AgentSettled {
            agent_id: "spawn-1".into(),
        })
        .await;
        let settled = frame(&ui);
        assert!(
            !settled.contains("waiting on"),
            "a settled child is not work the lead is waiting on (#433): \n{settled}"
        );
        assert!(
            settled.contains("\u{21e2} agent:Explore \"implement #355\""),
            "the row survives its settle — it is the child's record, not a spinner: \n{settled}"
        );
        assert!(
            settled.contains("\u{b7} 1 tools"),
            "the row keeps the tool count it ended on: \n{settled}"
        );
        let settled_row = settled
            .lines()
            .find(|line| line.contains("agent:Explore"))
            .expect("the settled row survives — it is the child's record");
        assert!(
            !settled_row.contains('\u{2596}'),
            "the live mark is gone once the loop stopped (#433): {settled_row}"
        );
        assert!(
            !settled.contains("\u{2714}") && !settled.contains("\u{2718}"),
            "a settle carries no verdict — ✔/✘ belongs to `AgentFinished`: \n{settled}"
        );
        assert!(
            !settled.contains("stop background agents"),
            "nothing is left to stop, so the stop hint is not advertised: \n{settled}"
        );

        // The outcome event still owns the mark, and it still lands.
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-1".into(),
            ok: true,
            detail: None,
        })
        .await;
        let done = frame(&ui);
        assert!(
            done.contains("\u{2714}"),
            "the terminal event still paints the outcome: \n{done}"
        );
    }

    /// #370 — the shape the pty gate caught: a BACKGROUND dispatch's Agent call returns before the
    /// child announces itself, and the dispatch event itself is what used to open a provisional
    /// row. Its `ToolCallFinished` then closed it `✔ 0s · 0 tools`, leaving that dead row beside
    /// the child's live one. The dispatch is not a row producer at all: only the child's own start
    /// is, so the ordering of the two events can no longer matter.
    #[tokio::test]
    async fn a_background_dispatch_is_not_a_row_of_its_own() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "toolu_bg".into(),
            name: "Agent".into(),
            input: serde_json::json!({
                "subagent_type": "general-purpose",
                "description": "watch the CI pipeline"
            }),
        })
        .await;
        assert_eq!(
            frame(&ui).matches("\u{21e2} agent:").count(),
            0,
            "a dispatch that has not spawned a child yet is not a tree row (#370): \n{}",
            frame(&ui)
        );
        // The background dispatch returns immediately, before the child announces itself.
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "toolu_bg".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "started in background".into(),
                data: None,
            },
        })
        .await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-bg".into(),
            kind: "general-purpose".into(),
            label: "watch the CI pipeline".into(),
        })
        .await;
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-bg".into(),
            call_id: "c1".into(),
            name: "Read".into(),
            input: serde_json::json!({ "file_path": "crates/jack-core/src/agent.rs" }),
        })
        .await;

        let live = frame(&ui);
        assert_eq!(
            live.matches("\u{21e2} agent:").count(),
            1,
            "the dispatch row and the child's own row are ONE row (#370): \n{live}"
        );
        let row = live
            .lines()
            .find(|line| line.contains("\u{21e2} agent:"))
            .unwrap_or_else(|| panic!("the child has no row at all (#370): \n{live}"));
        assert!(
            row.contains("\u{2596}"),
            "the child's row is LIVE although its dispatch call already returned (#370): \n{live}"
        );
        assert!(
            live.contains("\u{b7} 1 tools"),
            "the row carries the child's own tool count (#370): \n{live}"
        );

        // The same dispatch announced a second time — the field frame showed exactly this, a
        // closed `agent:agent "…" ✔ 0s · 0 tools` row beside the live one. A dispatch event is not
        // a row, so it cannot add one however many times it arrives.
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "toolu_bg".into(),
            name: "Agent".into(),
            input: serde_json::json!({
                "subagent_type": "general-purpose",
                "description": "watch the CI pipeline"
            }),
        })
        .await;
        let repeated = frame(&ui);
        assert_eq!(
            repeated.matches("\u{21e2} agent:").count(),
            1,
            "a repeated dispatch event opened a second row for one child (#370): \n{repeated}"
        );
    }

    /// #370 — the other half of the bug: a FINISHED child reports the time it took, not how long
    /// ago it started. The `jack-cli` pty gate reads rows while they are still running, so on its
    /// own it cannot see a missing finish stamp: a finished row would keep ageing a second a second.
    #[tokio::test]
    async fn a_finished_agent_row_stops_counting() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // Two children, so the finished one keeps its own row: a tree whose every agent has
        // finished collapses to the one-line summary and would hide the frozen figure.
        for (call_id, agent_id, brief) in [
            ("toolu-quick", "spawn-quick", "quick one"),
            ("toolu-slow", "spawn-slow", "slow one"),
        ] {
            ui.emit(UiEvent::ToolCallRequested {
                turn: 1,
                call_id: call_id.into(),
                name: "Agent".into(),
                input: serde_json::json!({ "subagent_type": "Explore", "description": brief }),
            })
            .await;
            ui.emit(UiEvent::AgentStarted {
                agent_id: agent_id.into(),
                kind: "Explore".into(),
                label: brief.into(),
            })
            .await;
        }
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-quick".into(),
            ok: true,
            detail: None,
        })
        .await;

        let row_of = |frame: &str| {
            frame
                .lines()
                .find(|line| line.contains("quick one"))
                .unwrap_or_else(|| panic!("the finished child lost its row:\n{frame}"))
                .to_string()
        };
        let at_finish = row_of(&frame(&ui));
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let later = row_of(&frame(&ui));
        assert_eq!(
            at_finish, later,
            "a finished agent row kept ageing instead of holding the duration it took (#370):\n\
             at finish: {at_finish}\n1.1s later: {later}"
        );
    }

    /// #373: while a sub-agent runs, the STATUS ROW (not just the activity tree) names it and its
    /// tool count, and the count advances as the child calls tools — so a healthy wait is visibly
    /// alive on the very line the operator watches. The assertions read the rendered frame.
    #[tokio::test]
    async fn the_status_row_names_the_running_subagent_and_its_tool_count() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "agent1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        let started = frame(&ui);
        assert!(
            started.contains("waiting on Explore \u{b7} 0 tools"),
            "the row names the child before its first call: \n{started}"
        );
        for (call, tools) in [("c1", 1usize), ("c2", 2)] {
            ui.emit(UiEvent::AgentToolCall {
                agent_id: "agent1".into(),
                call_id: call.into(),
                name: "Read".into(),
                input: serde_json::json!({"file_path": "src/agent.rs"}),
            })
            .await;
            let grown = frame(&ui);
            assert!(
                grown.contains(&format!("waiting on Explore \u{b7} {tools} tools")),
                "the count advances with the child's tool calls: \n{grown}"
            );
        }
        ui.emit(UiEvent::AgentFinished {
            agent_id: "agent1".into(),
            ok: true,
            detail: None,
        })
        .await;
        let done = frame(&ui);
        assert!(
            !done.contains("waiting on"),
            "the wait segment goes when the child finishes: \n{done}"
        );
    }

    /// Flatten one agent's captured transcript to text, so a test can assert its content without
    /// depending on styling or the pane it would be drawn in.
    fn transcript_text(ui: &TuiUi<TestBackend>, agent_id: &str) -> String {
        let transcripts = ui.agent_transcripts.lock().unwrap();
        let transcript = transcripts
            .get(agent_id)
            .unwrap_or_else(|| panic!("no captured transcript for {agent_id}"));
        transcript
            .lines
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The MAIN transcript flattened to text (the lead's conversation the operator reads).
    fn main_transcript_text(ui: &TuiUi<TestBackend>) -> String {
        ui.transcript
            .lock()
            .unwrap()
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// #515 gap 1: a reply that the language guard rejects AFTER it streamed onto the pane must
    /// not be left there as a rendered answer.
    ///
    /// This is the renderer half of the defect in issue #515 note 32922: the guard logged
    /// `action=redo` and the operator still read the wrong-language text, because the draft had
    /// already been painted twice over — once by the `AssistantTextDelta`s that streamed it and
    /// again by `AssistantTextDone`, which SEALS it as committed rows. `assistant_start` sits past
    /// those rows by then, so the reject arrives with the draft already outside the live block.
    ///
    /// Asserted on the MAIN transcript (the rows the operator reads), not on a frame: a frame is a
    /// viewport and could pass by simply scrolled past the offending row.
    #[tokio::test]
    async fn a_discarded_wrong_language_draft_leaves_no_answer_row() {
        const DRAFT: &str = "\u{4fee}\u{590d}\u{5df2}\u{90e8}\u{7f72}\u{3002}";
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // Exactly the order the driver produces: stream the reply, then its done — which seals the
        // block — and only then the guard's verdict, because the guard runs when the call ends.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: DRAFT.into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;

        // The negative control: before the discard the draft IS a rendered answer row, so the
        // assertion below can only pass because of the discard and not because nothing was drawn.
        let before = main_transcript_text(&ui);
        assert!(
            before.contains(DRAFT),
            "precondition: the rejected draft streamed onto the pane before the guard saw it:\n{before}"
        );

        ui.emit(UiEvent::AssistantDiscarded {
            turn: 1,
            cause: "wrong language".into(),
        })
        .await;

        let after = main_transcript_text(&ui);
        assert!(
            !after.contains(DRAFT),
            "the discarded draft is still a rendered answer row:\n{after}"
        );
        assert!(
            after.contains("[discarded] wrong language"),
            "the discard must leave a one-line marker in its place:\n{after}"
        );
    }

    /// #515 gap 1: the redone reply still renders, and it renders UNDER the marker rather than
    /// replacing it. Truncating the draft must not leave the block anchor pointing into rows that
    /// no longer exist, or the next answer streams into the void.
    #[tokio::test]
    async fn the_redone_answer_renders_below_the_discard_marker() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "\u{4fee}\u{590d}\u{5df2}\u{90e8}\u{7f72}\u{3002}".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::AssistantDiscarded {
            turn: 1,
            cause: "wrong language".into(),
        })
        .await;

        // The redo: the model's second answer, in the user's language.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "The fix is deployed.".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;

        let text = main_transcript_text(&ui);
        assert!(
            text.contains("The fix is deployed."),
            "the redone answer must reach the pane:\n{text}"
        );
        assert!(
            text.contains("[discarded] wrong language"),
            "the marker stays above the redone answer:\n{text}"
        );
        let marker = text.find("[discarded]").unwrap();
        let redone = text.find("The fix is deployed.").unwrap();
        assert!(
            marker < redone,
            "the marker must precede the answer it introduced:\n{text}"
        );
        assert!(
            !text.contains("\u{4fee}\u{590d}"),
            "the rejected draft came back:\n{text}"
        );
    }

    /// #387 slice 1: a child's text, reasoning and tool output are captured in that agent's OWN
    /// transcript, tagged by spawn id — and none of it reaches main's transcript, which keeps the
    /// folded-report contract (#180).
    #[tokio::test]
    async fn a_child_stream_is_captured_in_its_own_transcript_and_not_in_main() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-a".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        ui.emit(UiEvent::AgentThinkingDelta {
            agent_id: "spawn-a".into(),
            text: "THINK_A_MARK".into(),
        })
        .await;
        ui.emit(UiEvent::AgentTextDelta {
            agent_id: "spawn-a".into(),
            text: "AGENT_A_MARK".into(),
        })
        .await;
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-a".into(),
            call_id: "c1".into(),
            name: "Read".into(),
            input: serde_json::json!({ "file_path": "crates/jack-core/src/agent.rs" }),
        })
        .await;
        ui.emit(UiEvent::AgentToolOutput {
            agent_id: "spawn-a".into(),
            call_id: "c1".into(),
            content: serde_json::json!("AGENT_A_OUT"),
            is_error: false,
        })
        .await;
        ui.emit(UiEvent::AgentRoundFinished {
            agent_id: "spawn-a".into(),
        })
        .await;

        let own = transcript_text(&ui, "spawn-a");
        assert!(
            own.contains("Explore"),
            "the brief's kind is missing: \n{own}"
        );
        assert!(
            own.contains("map jack-core"),
            "the brief's label is missing: \n{own}"
        );
        assert!(
            own.contains("THINK_A_MARK"),
            "reasoning not captured: \n{own}"
        );
        assert!(
            own.contains("AGENT_A_MARK"),
            "child text not captured: \n{own}"
        );
        assert!(
            own.contains("AGENT_A_OUT"),
            "child tool output not captured beneath its call: \n{own}"
        );

        let main = main_transcript_text(&ui);
        for leak in ["AGENT_A_MARK", "THINK_A_MARK", "AGENT_A_OUT"] {
            assert!(
                !main.contains(leak),
                "a child stream leaked into MAIN's transcript ({leak}): \n{main}"
            );
        }
    }

    /// #387 slice 1: two concurrent agents keep two independent transcripts — the substrate the
    /// cycle view selects from. Interleaved deltas must not cross-contaminate.
    #[tokio::test]
    async fn two_agents_keep_separate_transcripts() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        for (id, label) in [("spawn-a", "agent a"), ("spawn-b", "agent b")] {
            ui.emit(UiEvent::AgentStarted {
                agent_id: id.into(),
                kind: "general-purpose".into(),
                label: label.into(),
            })
            .await;
        }
        ui.emit(UiEvent::AgentTextDelta {
            agent_id: "spawn-a".into(),
            text: "A_ONLY".into(),
        })
        .await;
        ui.emit(UiEvent::AgentTextDelta {
            agent_id: "spawn-b".into(),
            text: "B_ONLY".into(),
        })
        .await;

        let a = transcript_text(&ui, "spawn-a");
        let b = transcript_text(&ui, "spawn-b");
        assert!(a.contains("A_ONLY") && !a.contains("B_ONLY"), "a: \n{a}");
        assert!(b.contains("B_ONLY") && !b.contains("A_ONLY"), "b: \n{b}");
    }

    /// #387 slice 1: a finished agent's transcript survives until the NEXT user turn (the same
    /// lifetime as its row), so the cycle view can still open it after the agent is done.
    #[tokio::test]
    async fn a_finished_agent_transcript_survives_until_the_next_turn() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-done".into(),
            kind: "Explore".into(),
            label: "finished work".into(),
        })
        .await;
        ui.emit(UiEvent::AgentTextDelta {
            agent_id: "spawn-done".into(),
            text: "DONE_MARK".into(),
        })
        .await;
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-done".into(),
            ok: true,
            detail: None,
        })
        .await;
        assert!(
            transcript_text(&ui, "spawn-done").contains("DONE_MARK"),
            "a finished agent lost its transcript before the next turn"
        );
        ui.emit(UiEvent::TurnStarted { turn: 2 }).await;
        let transcripts = ui.agent_transcripts.lock().unwrap();
        assert!(
            !transcripts.contains_key("spawn-done"),
            "a finished agent's transcript outlived its turn"
        );
    }

    /// #387 slice 2: `shift+↓` cycles main → agent 1 → agent 2 → main, each view renders THAT
    /// agent's transcript under its own header, and main's own rows never appear in an agent view.
    #[tokio::test]
    async fn cycling_opens_each_agents_transcript_and_returns_to_main() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::UserTurn {
            turn: 1,
            text: "MAIN_MARK".into(),
        })
        .await;
        for (id, label, text) in [
            ("spawn-a", "alpha", "AGENT_A_MARK"),
            ("spawn-b", "beta", "AGENT_B_MARK"),
        ] {
            ui.emit(UiEvent::AgentStarted {
                agent_id: id.into(),
                kind: "Explore".into(),
                label: label.into(),
            })
            .await;
            ui.emit(UiEvent::AgentTextDelta {
                agent_id: id.into(),
                text: text.into(),
            })
            .await;
            ui.emit(UiEvent::AgentRoundFinished {
                agent_id: id.into(),
            })
            .await;
        }

        ui.cycle_agent(1);
        let first = frame(&ui);
        assert!(
            first.contains("agent 1/2"),
            "the header names the first agent of two: \n{first}"
        );
        assert!(
            first.contains("AGENT_A_MARK"),
            "the first agent's transcript is not on screen: \n{first}"
        );
        assert!(
            !first.contains("AGENT_B_MARK") && !first.contains("MAIN_MARK"),
            "an agent view rendered another conversation: \n{first}"
        );

        ui.cycle_agent(1);
        let second = frame(&ui);
        assert!(
            second.contains("agent 2/2") && second.contains("AGENT_B_MARK"),
            "the second agent's view did not open: \n{second}"
        );
        assert!(
            !second.contains("AGENT_A_MARK") && !second.contains("MAIN_MARK"),
            "the second agent's view leaked another conversation: \n{second}"
        );

        // main -> A -> B -> main: the ring wraps.
        ui.cycle_agent(1);
        let back = frame(&ui);
        assert!(
            !back.contains("agent 1/2") && !back.contains("agent 2/2"),
            "cycling past the last agent did not return to main: \n{back}"
        );
        assert!(
            back.contains("MAIN_MARK") && !back.contains("AGENT_A_MARK"),
            "main's transcript was not restored (or still held a child's text): \n{back}"
        );
    }

    /// #387 slice 2: `Esc` (the `to_main` action) returns from any agent view, and `shift+↑` from
    /// main wraps to the LAST agent. Main's scroll position survives a round trip.
    #[tokio::test]
    async fn esc_returns_from_any_view_and_main_scroll_is_restored() {
        let ui = TuiUi::new(TestBackend::new(100, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // Enough main rows that the pane is genuinely scrollable.
        for i in 0..80 {
            ui.emit(UiEvent::UserTurn {
                turn: 1,
                text: format!("MAIN_ROW_{i}"),
            })
            .await;
        }
        for (id, label, text) in [
            ("spawn-a", "alpha", "AGENT_A_MARK"),
            ("spawn-b", "beta", "AGENT_B_MARK"),
        ] {
            ui.emit(UiEvent::AgentStarted {
                agent_id: id.into(),
                kind: "Explore".into(),
                label: label.into(),
            })
            .await;
            ui.emit(UiEvent::AgentTextDelta {
                agent_id: id.into(),
                text: text.into(),
            })
            .await;
        }
        ui.scroll_up(5);
        let pinned = *ui.scroll_offset.lock().unwrap();
        assert!(
            pinned.is_some(),
            "the main view did not pin, so the restore arm could not be measured"
        );

        // shift+↑ from main wraps to the LAST agent.
        ui.cycle_agent(-1);
        let last = frame(&ui);
        assert!(
            last.contains("agent 2/2") && last.contains("AGENT_B_MARK"),
            "shift+↑ did not wrap from main to the last agent: \n{last}"
        );
        // Esc from the last agent returns to main.
        ui.to_main();
        let restored = frame(&ui);
        assert!(
            !restored.contains("agent 2/2"),
            "Esc did not return to main: \n{restored}"
        );
        assert!(
            !restored.contains("AGENT_B_MARK"),
            "main still rendered the agent's transcript: \n{restored}"
        );
        assert_eq!(
            *ui.scroll_offset.lock().unwrap(),
            pinned,
            "main's scroll position was not restored after the round trip"
        );
    }

    /// #387 slice 3: a mouse press on an agent's activity-pane row opens that agent's transcript —
    /// and consumes the press, so it never starts a text selection.
    #[tokio::test]
    async fn clicking_an_agent_row_opens_its_transcript() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        for (id, label, text) in [
            ("spawn-a", "alpha", "AGENT_A_MARK"),
            ("spawn-b", "beta", "AGENT_B_MARK"),
        ] {
            ui.emit(UiEvent::AgentStarted {
                agent_id: id.into(),
                kind: "Explore".into(),
                label: label.into(),
            })
            .await;
            ui.emit(UiEvent::AgentTextDelta {
                agent_id: id.into(),
                text: text.into(),
            })
            .await;
        }
        // Draw once so the frame records the hit table.
        let _ = frame(&ui);
        let row = ui
            .agent_hit_rows
            .lock()
            .unwrap()
            .iter()
            .find(|(_, id)| id.as_str() == "spawn-b")
            .map(|(y, _)| *y)
            .expect("the second agent row has no click hit");
        ui.on_mouse(MouseHint::Down(0, row));
        let opened = frame(&ui);
        assert!(
            opened.contains("agent 2/2") && opened.contains("AGENT_B_MARK"),
            "a click on agent B's row did not open its transcript: \n{opened}"
        );
        assert!(
            ui.selection.lock().unwrap().is_none(),
            "an agent-row click also started a text selection"
        );
    }

    /// §6.1 markdown: an inline link `[label](url)` renders as its **label** (underlined); when the
    /// target differs from the label the URL is appended dim in parentheses, so the transcript keeps
    /// where the link points (a terminal cannot click). A `[` that opens no well-formed link, and a
    /// link whose label equals its URL, are handled without a spurious parenthetical.
    #[test]
    fn markdown_links_render_their_label_and_url() {
        let spans = inline_spans("see [the docs](https://x.example/y) now", &Theme::dark());
        let texts: Vec<String> = spans.iter().map(|s| s.content.to_string()).collect();
        assert_eq!(
            texts,
            vec!["see ", "the docs", " (https://x.example/y)", " now"]
        );
        assert_eq!(spans[1].style.add_modifier, Modifier::UNDERLINED);

        // label == url → the parenthetical would be a duplicate; it is omitted.
        let same = inline_spans("[https://x.example](https://x.example)", &Theme::dark());
        assert_eq!(same.len(), 1);
        assert_eq!(same[0].content.to_string(), "https://x.example");
        assert_eq!(same[0].style.add_modifier, Modifier::UNDERLINED);

        // A bare `[` is not a link — the text is preserved. (It may be split across spans at the
        // `[`, but the concatenation is what renders, and it is unchanged.)
        let bare = inline_spans("array[0] = 1", &Theme::dark());
        let joined: String = bare.iter().map(|s| s.content.to_string()).collect();
        assert_eq!(joined, "array[0] = 1");
    }

    /// §6.1 markdown: a heading is bold **and** underlined (both emphasis modifiers).
    #[test]
    fn markdown_headings_are_bold_and_underlined() {
        let lines = render_markdown("## Title", &Theme::dark());
        assert_eq!(lines[0].spans[0].content.to_string(), "Title");
        assert_eq!(
            lines[0].spans[0].style.add_modifier,
            Modifier::BOLD | Modifier::UNDERLINED
        );
    }

    /// §6.1 performance: `has_markdown_syntax` gates a plain-text fast path (T-28). It must never
    /// say "no" for text with a real marker — or the marked line would be drawn as literal prose —
    /// and a plain paragraph must take the fast path and render byte-for-byte unchanged.
    #[test]
    fn markdown_fast_path_skips_the_lexer_for_plain_text() {
        // No marker → fast path.
        assert!(!has_markdown_syntax(
            "just a plain sentence, with punctuation."
        ));
        assert!(!has_markdown_syntax("line one\nline two\n\nline four"));

        // A marker of each kind → general path (over-inclusive is safe; under-inclusive is a bug).
        assert!(has_markdown_syntax("## Heading"));
        assert!(has_markdown_syntax("- bullet"));
        assert!(has_markdown_syntax("* bullet"));
        assert!(has_markdown_syntax("1. numbered"));
        assert!(has_markdown_syntax("> quote"));
        assert!(has_markdown_syntax("```rust"));
        assert!(has_markdown_syntax("| a | b |"));
        assert!(has_markdown_syntax("has **bold** inline"));
        assert!(has_markdown_syntax("has `code` inline"));
        assert!(has_markdown_syntax("a [link](https://x) here"));

        // Plain text renders unchanged: every line preserved, an empty line stays blank.
        let lines = render_markdown("hello\n\nworld", &Theme::dark());
        assert_eq!(lines.len(), 3);
        let joined = |l: &Line| {
            l.spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        assert_eq!(joined(&lines[0]), "hello");
        assert_eq!(joined(&lines[1]), "");
        assert_eq!(joined(&lines[2]), "world");

        // A marked line still takes the general path — the `##` marker is stripped, not rendered.
        let heading = render_markdown("## Heading", &Theme::dark());
        assert_eq!(heading[0].spans[0].content.to_string(), "Heading");
    }

    /// T-29 (§6.1): parsed Markdown is cached by **source string**, so a streaming re-render does
    /// not re-lex the blocks that did not change. The hit/miss counters are the observable here —
    /// a pty cannot see re-lex counts (ratatui diff-renders only changed cells, #209), so this is
    /// the pin for the cache itself; the transcript stays byte-identical either way.
    #[test]
    fn markdown_blocks_are_cached_by_source_string_while_streaming() {
        let theme = Theme::dark();
        let mut cache = MarkdownCache::default();
        // A heading, a fence (the expensive block), and a prose tail — no blank lines, so each
        // block is distinct and a cold render is exactly one miss per block.
        let first = "# Title\n```rust\nfn a() { 1 }\n```\ntail";
        let lines = render_markdown_cached(first, &theme, tool_render::ROW_WRAP, &mut cache);
        let blocks = cache.misses;
        assert_eq!(cache.hits, 0, "a cold cache cannot hit");
        assert_eq!(blocks, 3, "heading + fence + tail, each parsed once");

        // The same text again: every block hits and nothing is re-rendered.
        let again = render_markdown_cached(first, &theme, tool_render::ROW_WRAP, &mut cache);
        assert_eq!(cache.misses, blocks, "no block re-rendered");
        assert_eq!(cache.hits, blocks, "every block hit once");
        assert_eq!(format!("{lines:?}"), format!("{again:?}"));

        // A streaming delta appends one line: only that NEW line is parsed; the prefix hits.
        let _ = render_markdown_cached(
            &format!("{first}\nmore"),
            &theme,
            tool_render::ROW_WRAP,
            &mut cache,
        );
        assert_eq!(
            cache.misses,
            blocks + 1,
            "only the appended line is new; the unchanged blocks were reused"
        );
        assert_eq!(cache.hits, blocks * 2, "each unchanged block hit again");
    }

    /// The rendered text of a line (spans concatenated), for the #717 width/alignment checks.
    fn line_text(line: &Line<'static>) -> String {
        line.spans
            .iter()
            .map(|s| s.content.to_string())
            .collect::<String>()
    }

    /// The display width of the line — `Line::width` is unicode-aware, so an em dash is two.
    fn line_width(line: &Line<'static>) -> usize {
        line.width()
    }

    /// The column indexes at which `bar` (a box-drawing glyph) appears in the line.
    fn bar_cols(line: &str, bar: char) -> Vec<usize> {
        line.chars()
            .enumerate()
            .filter(|(_, c)| *c == bar)
            .map(|(i, _)| i)
            .collect()
    }

    /// The reported failure, verbatim in shape (#717): a three-column table of the kind an answer
    /// carries (Artifact | What it's for | Honest status) with long cells.
    fn reported_table() -> Vec<Vec<String>> {
        vec![
            vec![
                "Artifact".into(),
                "What it's for".into(),
                "Honest status".into(),
            ],
            vec![
                "the transcript fold table".into(),
                "deciding where a long answer row breaks, one row at a time".into(),
                "unverified against a live pane; the row shape is asserted, not the CPU".into(),
            ],
            vec![
                "the markdown block cache".into(),
                "reusing an unchanged block across the re-renders of one streaming message".into(),
                "works, and the T-29 tests pin the hit/miss split".into(),
            ],
        ]
    }

    /// #717 at each width the issue names: the table FITS the pane, its bars line up down the
    /// block, and not one cell character is dropped by the fitting.
    #[test]
    fn a_wide_table_fits_the_pane_and_keeps_its_bars_level() {
        let theme = Theme::dark();
        for width in [60usize, 100, 160] {
            let lines = render_table(&reported_table(), width, &theme);
            assert!(!lines.is_empty(), "a table renders at {width}");
            for line in &lines {
                assert!(
                    line_width(line) <= width,
                    "row {:?} is {} wide at a {width}-cell pane",
                    line_text(line),
                    line_width(line)
                );
            }
            // Every ruled row carries the same bar columns, so the grid is straight. The shape is
            // fixed: top rule, header, rule, body…, bottom rule. The header is found by POSITION,
            // not by its text — at a stripped width a header word is itself wrapped ("Arti" /
            // "fact"), so searching for the whole word would miss it.
            let header = line_text(&lines[1]);
            assert!(
                lines.len() >= 4 && line_text(&lines[0]).contains('\u{250c}'),
                "the block opens with a corner rule and carries a header: {header:?}"
            );
            let expected = bar_cols(&header, '\u{2502}');
            assert!(
                expected.len() >= 4,
                "the header carries a left bar, two separators and a right bar: {header:?}"
            );
            for line in &lines {
                let text = line_text(line);
                if !text.contains('\u{2502}') {
                    continue;
                }
                assert_eq!(
                    bar_cols(&text, '\u{2502}'),
                    expected,
                    "row {text:?} is out of line at a {width}-cell pane"
                );
            }
            // Every cell's text survives: the table is wrapped, never truncated. A narrow column
            // hard-breaks a long word across rows AND the other columns' text sits between the
            // halves on the same screen row, so the check reconstructs each COLUMN — split every
            // row on the separator, append just that column's glyphs down the block. Only a
            // dropped character can make one of these words miss.
            let cols = reported_table().iter().map(Vec::len).max().unwrap_or(0);
            let mut columns: Vec<String> = vec![String::new(); cols];
            for line in &lines {
                let text = line_text(line);
                for (c, cell) in text.split('\u{2502}').enumerate().skip(1).take(cols) {
                    columns[c - 1].extend(cell.chars().filter(char::is_ascii_alphanumeric));
                }
            }
            for word in ["transcript", "reusing", "unverified", "blockcache"] {
                assert!(
                    columns.iter().any(|column| column.contains(word)),
                    "cell text {word:?} was lost at {width}; columns = {columns:?}"
                );
            }
            // And it really did have to work: the table's natural width (longest cell per column,
            // plus a border and two spaces each) exceeds the two narrow panes.
            let natural: usize = (0..cols)
                .map(|c| {
                    reported_table()
                        .iter()
                        .filter_map(|r| r.get(c))
                        .map(|cell| cell.chars().count())
                        .max()
                        .unwrap_or(0)
                        + 3
                })
                .sum::<usize>()
                + 1;
            if width < natural {
                assert!(
                    lines.len() > reported_table().len(),
                    "the {natural}-wide table must become more rows than its {} at {width}",
                    reported_table().len()
                );
            }
        }
    }

    /// #717: width is measured on the RENDERED cell in DISPLAY columns — an em dash and an arrow
    /// are two cells each, and `**bold**` is measured without its markers — so the columns stay
    /// aligned and the row fits.
    #[test]
    fn wide_and_styled_glyphs_keep_the_columns_aligned() {
        let theme = Theme::dark();
        let rows = vec![
            vec!["Glyph".to_string(), "Meaning".to_string()],
            vec![
                "an \u{2014} em dash and a \u{2192} arrow".to_string(),
                "**bold** here".to_string(),
            ],
            vec!["short".to_string(), "plain".to_string()],
        ];
        let lines = render_table(&rows, 60, &theme);
        let header = lines
            .iter()
            .find(|l| line_text(l).contains("Glyph"))
            .map(line_text)
            .expect("the header row is drawn");
        let expected = bar_cols(&header, '\u{2502}');
        for line in &lines {
            let text = line_text(line);
            assert!(
                line_width(line) <= 60,
                "row {text:?} is {} wide",
                line_width(line)
            );
            if text.contains('\u{2502}') {
                assert_eq!(
                    bar_cols(&text, '\u{2502}'),
                    expected,
                    "wide glyphs knocked row {text:?} out of line"
                );
            }
        }
        // The text is drawn without its markdown markers, and styled bold.
        let bold = lines
            .iter()
            .flat_map(|l| l.spans.iter())
            .find(|s| s.content.contains("bold"))
            .expect("the bold cell is drawn");
        assert_eq!(bold.style.add_modifier, Modifier::BOLD);
        assert!(!line_text(
            lines
                .iter()
                .find(|l| line_text(l).contains("bold"))
                .expect("the row is drawn")
        )
        .contains("**"));
    }

    /// #717: a pane too narrow for the grid falls back to the stacked `Header: value` form — the
    /// data and its header stay together and NOTHING is drawn as a squeezed two-cell grid.
    #[test]
    fn a_six_column_table_at_a_narrow_width_stacks() {
        let theme = Theme::dark();
        let rows = vec![
            vec![
                "One".into(),
                "Two".into(),
                "Three".into(),
                "Four".into(),
                "Five".into(),
                "Six".into(),
            ],
            vec![
                "alpha".into(),
                "beta".into(),
                "gamma".into(),
                "delta".into(),
                "epsilon".into(),
                "zeta".into(),
            ],
        ];
        let lines = render_table(&rows, 40, &theme);
        let text = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        // No vertical bars: it is not a grid.
        assert!(
            !text.contains('\u{2502}'),
            "a 40-cell pane stacks a six-column table rather than drawing slivers: {text:?}"
        );
        // Every header labels its own value, and every value is present.
        for (header, value) in [
            ("One", "alpha"),
            ("Two", "beta"),
            ("Three", "gamma"),
            ("Four", "delta"),
            ("Five", "epsilon"),
            ("Six", "zeta"),
        ] {
            assert!(
                text.contains(&format!("{header}: {value}")),
                "{header}: {value} missing from the stacked form: {text:?}"
            );
        }
        for line in &lines {
            assert!(line_width(line) <= 40, "a stacked row overflows: {line:?}");
        }
    }

    /// #717: the width is in the table's cache key, so a RESIZE re-flows it — a table cached at a
    /// wide pane is not replayed unchanged into a narrow one.
    #[test]
    fn a_resize_re_renders_a_cached_table() {
        let theme = Theme::dark();
        let mut cache = MarkdownCache::default();
        let doc = "| a | b |\n|---|---|\n| a long cell that must wrap when narrow | second |";
        let wide = render_markdown_cached(doc, &theme, 160, &mut cache);
        let narrow = render_markdown_cached(doc, &theme, 40, &mut cache);
        assert!(wide.iter().all(|l| line_width(l) <= 160));
        assert!(
            narrow.iter().all(|l| line_width(l) <= 40),
            "the narrow render must re-fit, not replay the 160-wide block"
        );
        // Re-rendering at the wide width again hits the ORIGINAL wide entry, byte for byte.
        let again = render_markdown_cached(doc, &theme, 160, &mut cache);
        assert_eq!(format!("{wide:?}"), format!("{again:?}"));
    }

    /// T-29: the cache is an optimisation, never a rendering change — a cached multi-block
    /// document renders identically to a cold render.
    #[test]
    fn cached_markdown_renders_identically_to_a_cold_render() {
        let theme = Theme::dark();
        let doc = "## Title\n- one **bold**\n> quote\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n```rust\nlet x = \"str\";\n```\ntail";
        let cold = render_markdown(doc, &theme);
        let mut cache = MarkdownCache::default();
        let warm = render_markdown_cached(doc, &theme, tool_render::ROW_WRAP, &mut cache);
        assert_eq!(format!("{cold:?}"), format!("{warm:?}"));
    }

    /// T-29: the cache is bounded — a long session cannot grow it without limit.
    #[test]
    fn markdown_cache_is_bounded() {
        let theme = Theme::dark();
        let mut cache = MarkdownCache::default();
        for n in 0..MARKDOWN_CACHE_CAP + 10 {
            let _ = render_markdown_cached(
                &format!("tail {n}"),
                &theme,
                tool_render::ROW_WRAP,
                &mut cache,
            );
            assert!(cache.entries.len() <= MARKDOWN_CACHE_CAP);
        }
        // The cap was reached and the set was dropped, so the final size is the overflow past
        // the last clear — never the full run of entries.
        assert!(cache.entries.len() < MARKDOWN_CACHE_CAP);
    }

    /// T-29 end-to-end at the renderer seam: a live assistant delta reuses the cached prefix
    /// blocks. Driven through the same `AssistantTextDelta` the runner emits.
    #[tokio::test]
    async fn a_streaming_delta_reuses_cached_blocks() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "## Head\n".into(),
        })
        .await;
        let misses_after_prefix = ui.markdown_cache.lock().unwrap().misses;
        assert!(
            misses_after_prefix > 0,
            "the first delta populates the cache"
        );

        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "second line\n".into(),
        })
        .await;
        let cache = ui.markdown_cache.lock().unwrap();
        assert!(
            cache.hits > 0,
            "the unchanged heading block was reused (hits={}, misses={})",
            cache.hits,
            cache.misses
        );
        assert!(
            cache.misses > misses_after_prefix,
            "the appended line was parsed (misses={})",
            cache.misses
        );
    }

    /// T-29: a theme swap re-hues fenced code, whose cached lines hold **resolved** colours — so
    /// `set_theme` must empty the cache or the old palette would survive it.
    #[test]
    fn changing_the_theme_invalidates_cached_markdown() {
        let ui = TuiUi::new(TestBackend::new(40, 8));
        ui.markdown_cache
            .lock()
            .unwrap()
            .entries
            .insert("stale".into(), Vec::new());
        ui.set_theme(Theme::new(
            "custom",
            &[(Token::CodeKeyword, crate::theme::Rgb::new(1, 2, 3))],
        ));
        assert!(
            ui.markdown_cache.lock().unwrap().entries.is_empty(),
            "cached blocks must not outlive the theme they were drawn with"
        );
    }

    /// #145: the user's turn is attributed on its own line, before the assistant's reply, in a
    /// form the model cannot produce by quoting the prompt back.
    #[tokio::test]
    async fn user_turn_is_attributed_before_the_reply() {
        let ui = TuiUi::new(TestBackend::new(60, 10));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::UserTurn {
            turn: 1,
            text: "MARKER".into(),
        })
        .await;
        // The assistant quotes the prompt back verbatim — the false-positive hazard.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "MARKER".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let text = frame(&ui);
        let lines: Vec<&str> = text.lines().collect();
        let user = lines
            .iter()
            .position(|l| l.contains("operator@jack \u{276f} MARKER"));
        let reply = lines.iter().position(|l| l.contains("\u{2502} MARKER"));
        assert!(
            user.is_some(),
            "the user's turn needs its own attribution: \n{text}"
        );
        assert!(reply.is_some(), "the reply is attributed: \n{text}");
        assert!(
            user < reply,
            "the user's turn must appear before the reply: \n{text}"
        );
    }

    /// #319: the user's turn is a **typed command** — a full-width rule opens the exchange, the
    /// prompt wordmark leads the text, and the band runs from column 0 to the pane edge.
    #[tokio::test]
    async fn a_user_turn_is_a_command_on_a_full_width_band() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::UserTurn {
            turn: 1,
            text: "fix the failing test".into(),
        })
        .await;
        let screen = frame(&ui);
        let rows: Vec<&str> = screen.lines().collect();
        let user = rows
            .iter()
            .position(|r| r.starts_with(USER_PROMPT))
            .unwrap_or_else(|| panic!("the prompt row is missing: \n{screen}"));
        assert!(
            rows[user].contains("fix the failing test"),
            "the operator's words follow the prompt: {screen}"
        );
        assert_eq!(
            rows[user - 1],
            EXCHANGE_RULE.repeat(60),
            "a full-width rule opens the exchange: \n{screen}"
        );
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let band = Theme::dark().resolve(Token::UserBand);
        assert_eq!(
            buf[(0, user as u16)].bg,
            band,
            "the band starts at column 0: \n{screen}"
        );
        assert_eq!(
            buf[(59, user as u16)].bg,
            band,
            "the band reaches the pane edge: \n{screen}"
        );
    }

    /// #795: the band must survive the SHIPPED default. `toxic` names the operator's turn
    /// `[hh:mm] <nick> text` instead of the `operator@jack ❯ ` wordmark, and `decorate_row` used
    /// to recognise only that wordmark — so on the default theme every user turn painted bare,
    /// which is the exact regression `check_speaker_colour` reds in the `tui-parity` job.
    #[tokio::test]
    async fn a_toxic_user_turn_keeps_its_band() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        ui.emit(UiEvent::UserTurn {
            turn: 1,
            text: "fix the failing test".into(),
        })
        .await;
        let screen = frame(&ui);
        let rows: Vec<&str> = screen.lines().collect();
        let user = rows
            .iter()
            .position(|r| r.contains("<@bob>") || r.contains("<bob>"))
            .unwrap_or_else(|| panic!("the nick row is missing: \n{screen}"));
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let band = Theme::irc().resolve(Token::UserBand);
        assert_eq!(
            buf[(0, user as u16)].bg,
            band,
            "the toxic turn starts on the band: \n{screen}"
        );
        assert_eq!(
            buf[(59, user as u16)].bg,
            band,
            "the toxic band reaches the pane edge: \n{screen}"
        );
    }

    /// #319: Jack's reply is a machine block — a `[jack] HH:MM:SSZ` header, then every body row
    /// behind the accent gutter, so the two speakers never look alike. The clock's SHAPE is
    /// asserted here; its determinism is the capture harness's (it pins [`CLOCK_ENV`]), pinned by
    /// the pin assertion at the end of this test.
    ///
    /// The shape arm below renders an UNPINNED header, so it depends on `JACK_TUI_CLOCK` being
    /// unset in the job that runs it. That holds today; if a job ever exports the pin into
    /// `test`/`msrv-floor`, this reds for the env, not for a shape regression.
    #[tokio::test]
    async fn jacks_reply_opens_with_its_header_and_hangs_on_the_gutter() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "first line\nsecond line".into(),
        })
        .await;
        // While streaming, the partial final line is withheld by design (T-18); the gutter's
        // full-height promise is asserted on the settled message, so complete the stream.
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let screen = frame(&ui);
        let rows: Vec<&str> = screen.lines().collect();
        let header = rows
            .iter()
            .position(|r| r.starts_with(JACK_LABEL))
            .unwrap_or_else(|| panic!("the `[jack]` header is missing: \n{screen}"));
        let head = rows[header].trim_end();
        let clock = head
            .strip_prefix(&format!("{JACK_LABEL} "))
            .unwrap_or_else(|| panic!("`{JACK_LABEL} ` must lead the header, got {head:?}"));
        let bytes = clock.as_bytes();
        // #758: the DEFAULT zone is LOCAL, so the header is `HH:MM:SS` with no `Z` -- the suffix
        // is what used to claim UTC. The `Z` form is asserted by the zone test below.
        assert!(
            bytes.len() == 8
                && bytes[2] == b':'
                && bytes[5] == b':'
                && bytes[..2].iter().all(u8::is_ascii_digit)
                && bytes[3..5].iter().all(u8::is_ascii_digit)
                && bytes[6..8].iter().all(u8::is_ascii_digit),
            "the header carries HH:MM:SS (local), got {clock:?}: \n{screen}"
        );
        // The live clock is the one nondeterministic cell in the grid; the capture harness pins
        // it, so this asserts the pin is honoured verbatim rather than re-formatted.
        assert_eq!(header_clock(Some("00:00:00Z"), ClockZone::Utc), "00:00:00Z");
        // #758: a pin is honoured verbatim in either zone -- the capture harness owns the bytes.
        assert_eq!(
            header_clock(Some("00:00:00Z"), ClockZone::Local),
            "00:00:00Z"
        );
        // The elapsed pin is the second nondeterministic cell (the spinner frame steps every
        // 120 ms): a valid pin is honoured, an absent or malformed one leaves the live clock in
        // charge rather than silently drawing step 0.
        assert_eq!(pinned_elapsed(Some("0")), Some(0));
        assert_eq!(pinned_elapsed(Some(" 240 ")), Some(240));
        assert_eq!(pinned_elapsed(None), None);
        assert_eq!(pinned_elapsed(Some("soon")), None);
        let body = rows
            .iter()
            .position(|r| r.starts_with(JACK_GUTTER) && r.contains("first line"))
            .unwrap_or_else(|| panic!("the first body row is not on the gutter: \n{screen}"));
        assert!(
            rows[body + 1].starts_with(JACK_GUTTER) && rows[body + 1].contains("second line"),
            "the gutter runs the full height of the reply: \n{screen}"
        );
    }

    /// #319: `NO_COLOR` keeps the shapes (prompt wordmark, rule, gutter) and drops the band — the
    /// speakers are still separated when no hue is available.
    ///
    /// Presence is only half of it, and the weaker half. Everything asserted below proves each mark
    /// SURVIVES the colourless path; none of it proves the marks stay APART — a render that stamped
    /// both on one row would pass every assertion here while destroying the one property #319 exists
    /// to protect ("it is really hard to say which message is jack which is user"). So the
    /// SEPARATION assertions at the end are the point of this test, not a garnish.
    ///
    /// This is the same disjointness `check_speaker_identity` grades on a Jack grid
    /// (`conformance/tools/tui_parity_gate.py:2519`), restated in Rust because that gate CANNOT reach
    /// this frame: it force-neutralises `NO_COLOR` on every capture (`:5746`) and refuses to grade a
    /// frame carrying no colour at all (`:2615`), which is exactly what `mono()` produces. The
    /// colourless path is therefore graded here or nowhere, which is why #319 lists it as its own
    /// done-when item.
    #[tokio::test]
    async fn no_color_keeps_the_shapes_and_drops_the_band() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.set_theme(Theme::mono());
        ui.emit(UiEvent::UserTurn {
            turn: 1,
            text: "mono turn".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "mono reply".into(),
        })
        .await;
        let screen = frame(&ui);
        let rows: Vec<&str> = screen.lines().collect();
        let user = rows
            .iter()
            .position(|r| r.starts_with(USER_PROMPT))
            .unwrap_or_else(|| panic!("the prompt survives NO_COLOR: \n{screen}"));
        assert_eq!(
            rows[user - 1],
            EXCHANGE_RULE.repeat(60),
            "the rule survives NO_COLOR: \n{screen}"
        );
        assert!(
            rows.iter()
                .any(|r| r.starts_with(JACK_GUTTER) && r.contains("mono reply")),
            "the gutter survives NO_COLOR: \n{screen}"
        );
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        assert_eq!(
            buf[(59, user as u16)].bg,
            Theme::mono().resolve(Token::UserBand),
            "no band is painted when colour is off: \n{screen}"
        );

        // ---- SEPARATION: the claim the shapes exist FOR, and the half this test was missing ----
        // `rows` above are the full-width buffer lines, so `.starts_with` is an anchored column-0
        // test: these are the marks as a reader actually sees them down the left edge.
        let prompt_rows: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.starts_with(USER_PROMPT))
            .map(|(i, _)| i)
            .collect();
        let gutter_rows: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.starts_with(JACK_GUTTER))
            .map(|(i, _)| i)
            .collect();

        // One submitted turn draws ONE command row. Two means the prompt was echoed rather than
        // drawn — the pre-#319 reading where the two turns looked alike.
        assert_eq!(
            prompt_rows.len(),
            1,
            "one submitted turn must draw exactly one prompt row, got {prompt_rows:?}: \n{screen}"
        );
        assert!(
            !gutter_rows.is_empty(),
            "Jack's block must keep its gutter with no colour: \n{screen}"
        );

        // DISJOINT MARKS — the two speakers must not share a shape. Checked from both directions,
        // because either stamp can leak: a gutter painted into the user's row, or the user's
        // wordmark carried by a reply row. The first is redundant against the anchored prefixes
        // today, and is kept deliberately: it is the assertion that would FIRE if a future render
        // put both marks on one row, which is the regression this test exists to catch.
        for &i in &prompt_rows {
            assert!(
                !rows[i].starts_with(JACK_GUTTER),
                "row {i} wears BOTH the user wordmark and the reply gutter: \n{screen}"
            );
            assert!(
                !rows[i].contains(JACK_GUTTER),
                "the user's turn at row {i} carries the reply gutter — the two speakers share a \
                 mark, so with no hue available nothing tells them apart: \n{screen}"
            );
        }
        for &i in &gutter_rows {
            assert!(
                !rows[i].contains(USER_PROMPT.trim_end()),
                "the reply row {i} carries the user's wordmark: the two speakers share a mark, so \
                 with no hue available nothing tells them apart: \n{screen}"
            );
        }

        // And the reply keeps its own header, which is what #319 says replaces the arrow label. A
        // gutter with no `[jack]` header would still be a straight left edge, but nothing would name
        // the speaker — half of what the header is for.
        assert!(
            rows.iter().any(|r| r.contains(JACK_LABEL)),
            "the `[jack]` header must survive NO_COLOR: \n{screen}"
        );
    }

    /// The text of one rendered banner row, with every span's content joined back together.
    fn banner_row_text(row: &Line<'_>) -> String {
        row.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// #319: the startup mark is the whole art on a roomy frame, the compact wordmark when the frame
    /// is narrower than [`crate::splash::ART_MIN_WIDTH`], and absent when the frame is too short to
    /// hold it without squeezing the transcript.
    #[test]
    fn the_banner_collapses_and_yields_to_a_small_frame() {
        let theme = Theme::dark();
        let rendition = crate::splash::Rendition::Primary;
        let roomy = banner_lines(90, 30, &theme, rendition, None);
        assert_eq!(
            roomy.len(),
            crate::splash::ART_HEIGHT,
            "the whole art on a roomy frame"
        );
        // The art is shading, not a solid block face: its first inked row is the dim top of the
        // brush stroke, so the glyph present there is the light-shade `░`.
        assert!(banner_row_text(&roomy[0]).contains('\u{2591}'));
        // #493: the bottom row is the stroke's closing tail, not more stem.
        let bottom = banner_row_text(&roomy[crate::splash::ART_HEIGHT - 1]);
        assert!(
            bottom.contains('\u{2580}') || bottom.contains('\u{2584}'),
            "the mark must terminate: {bottom:?}"
        );
        let narrow = banner_lines(
            crate::splash::ART_MIN_WIDTH - 1,
            24,
            &theme,
            rendition,
            None,
        );
        assert_eq!(narrow.len(), 1, "one-row wordmark");
        assert_eq!(banner_row_text(&narrow[0]), crate::splash::COMPACT);
        assert!(
            banner_lines(39, 30, &theme, rendition, None).is_empty(),
            "too narrow"
        );
        assert!(
            banner_lines(90, 20, &theme, rendition, None).is_empty(),
            "too short"
        );
    }

    /// #809: a session that already has text draws ONE banner row, never the art. This is the
    /// resumed-session defect: 28 rows of picture above the transcript until the operator typed.
    #[test]
    fn a_session_with_text_keeps_only_one_banner_row() {
        let ui = TuiUi::new(TestBackend::new(120, 40));
        ui.set_rendition(crate::splash::Rendition::Primary);
        // Fresh: the full art, far taller than the one row a session with text may keep.
        let fresh = frame(&ui);
        let fresh_rows = fresh.lines().filter(|l| !l.trim().is_empty()).count();
        assert!(fresh_rows > 10, "a fresh session greets with the art");
        // A restored session collapses before its first frame.
        ui.begin_replay();
        let resumed = painted(&ui);
        let art_rows = resumed
            .lines()
            .take(crate::splash::IRC_ART_HEIGHT)
            .filter(|l| l.contains('\u{2580}') || l.contains('\u{2584}'))
            .count();
        assert_eq!(art_rows, 0, "no art rows on a resumed session:\n{resumed}");
        assert!(
            resumed.lines().filter(|l| !l.trim().is_empty()).count() < fresh_rows,
            "the collapsed frame is shorter than the art"
        );
    }

    /// #809: `ui.splash: off` draws no banner at all, and `compact` never draws the art even on a
    /// fresh session.
    #[test]
    fn the_splash_mode_gates_the_art() {
        let off = TuiUi::new(TestBackend::new(120, 40));
        off.set_rendition(crate::splash::Rendition::Primary);
        off.set_theme(Theme::toxic());
        off.set_splash_mode(crate::splash::SplashMode::Off);
        let screen = frame(&off);
        assert!(
            !screen.contains('\u{2591}') && !screen.contains('\u{2588}'),
            "off draws nothing:\n{screen}"
        );

        let compact = TuiUi::new(TestBackend::new(120, 40));
        compact.set_rendition(crate::splash::Rendition::Primary);
        compact.set_theme(Theme::toxic());
        compact.set_splash_mode(crate::splash::SplashMode::Compact);
        let screen = frame(&compact);
        assert!(
            screen.contains(crate::splash::IRC_COMPACT.trim()),
            "compact shows the one-row mark:\n{screen}"
        );
    }

    /// #809: the rendered splash carries the art's OWN indices (38;5;226 etc.), not resolved theme
    /// RGB — the approved acid palette, drawn as approved.
    #[test]
    fn the_rendered_splash_keeps_the_literal_colours() {
        let ui = TuiUi::new(TestBackend::new(120, 40));
        ui.set_rendition(crate::splash::Rendition::Primary);
        ui.set_theme(Theme::toxic());
        let _ = frame(&ui);
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let mut seen = std::collections::HashSet::new();
        for y in 0..crate::splash::IRC_ART_HEIGHT as u16 {
            for x in 0..120u16 {
                if let ratatui::style::Color::Indexed(i) = buf[(x, y)].fg {
                    seen.insert(i);
                }
            }
        }
        // The approved acid ramp, drawn literally rather than re-mapped to theme RGB.
        for want in [226u8, 154, 82, 40] {
            assert!(
                seen.contains(&want),
                "index {want} missing from the frame: {seen:?}"
            );
        }
        // Every INKED art cell carries a literal index — none is an RGB the theme resolved. This is
        // the defect itself: a role-mapped cell came out tan/muted green instead of acid.
        for y in 0..crate::splash::IRC_ART_HEIGHT as u16 {
            for x in 0..crate::splash::IRC_ART_WIDTH as u16 {
                let cell = &buf[(x, y)];
                if cell.symbol().trim().is_empty() {
                    continue; // a transparent cell carries no colour
                }
                assert!(
                    matches!(cell.fg, ratatui::style::Color::Indexed(_)),
                    "art cell ({x},{y}) took its colour from the theme: {:?}",
                    cell.fg
                );
            }
        }
    }

    /// #809: the animation stops once the session loads. `splash_tick` is a no-op afterwards, which
    /// is what lets the launch's timer exit and an idle session repaint nothing for a mark already
    /// read. The frame counter is checked too: a stopped animation must not keep advancing it.
    #[test]
    fn the_splash_animation_stops_after_load() {
        let ui = TuiUi::new(TestBackend::new(120, 40));
        // Nothing animates until the launch starts it, so a scripted renderer keeps a still frame.
        assert!(!ui.splash_animating());
        ui.splash_tick();
        assert!(!ui.splash_animating());
        ui.splash_start();
        assert!(ui.splash_animating());
        ui.splash_tick();
        assert!(ui.splash_animating());
        // Loaded: the flag clears and further ticks are inert.
        ui.splash_loaded();
        assert!(!ui.splash_animating());
        ui.splash_tick();
        assert!(!ui.splash_animating());
        // Idempotent — a second load call is not an error and does not restart anything.
        ui.splash_loaded();
        assert!(!ui.splash_animating());
    }

    /// #809: the animation overlays the picture rather than replacing it — an animated frame draws
    /// the word AND the rising bubbles, and once loaded the bubbles are gone while the word stays.
    #[test]
    fn the_animated_frame_carries_the_wordmark_and_the_bubbles() {
        let ui = TuiUi::new(TestBackend::new(120, 40));
        ui.set_rendition(crate::splash::Rendition::Primary);
        ui.set_theme(Theme::toxic());
        ui.splash_start();
        let animated = frame(&ui);
        assert!(
            animated
                .chars()
                .any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)),
            "the animated frame lost the word:\n{animated}"
        );
        // A bubble is aloft at frame 0 by construction (`overlay(0)` never returns an empty frame).
        // Read the STRIP, not the whole frame: the `-!-` info column reads "for commands" and its
        // `o` would satisfy a bare `contains('o')` even with every bubble absent.
        let aloft = bubble_strip(&ui);
        assert!(
            aloft
                .chars()
                .any(|c| matches!(c, 'o' | '\u{b0}' | '\u{2218}' | '\u{b7}')),
            "the animated frame carries no bubble in its strip:\n{animated}"
        );
        // Ticking moves the bubbles on.
        ui.splash_tick();
        assert_ne!(animated, frame(&ui), "the animation did not advance");
        // Loaded: the word stays, the bubbles stop.
        ui.splash_loaded();
        let still = frame(&ui);
        assert!(
            still
                .chars()
                .any(|c| ('\u{2800}'..='\u{28ff}').contains(&c)),
            "the still frame lost the word:\n{still}"
        );
        let strip = bubble_strip(&ui);
        assert!(
            !strip
                .chars()
                .any(|c| matches!(c, 'o' | '\u{b0}' | '\u{2218}' | '\u{b7}')),
            "a bubble survived the load:\n{still}"
        );
    }

    /// #809: the compact mark obeys the SAME frame floor as the art. A six-row frame is the first
    /// height that still affords the transcript its one row (`gate101`), so the mark must not draw
    /// there and take it back.
    #[test]
    fn the_compact_mark_respects_the_frame_floor() {
        let theme = Theme::dark();
        assert!(
            compact_banner(120, 5, &theme, None).is_empty(),
            "no transcript row to spare"
        );
        assert_eq!(compact_banner(120, 24, &theme, None).len(), 1);
        assert!(
            compact_banner(39, 30, &theme, None).is_empty(),
            "too narrow for any banner"
        );
        assert_eq!(
            compact_banner(120, 24, &theme, Some("memory: judge DOWN")).len(),
            2
        );
    }

    /// #798 item 3: a judge that is down must be readable on the DEFAULT splash, not only under the
    /// `irc` theme whose facts row the warning was first written for. It is one extra dim row, on
    /// both the art and the compact wordmark, and it leaves the healthy banner untouched.
    #[test]
    fn the_splash_carries_the_memory_health_fact_when_there_is_one() {
        let theme = Theme::dark();
        let rendition = crate::splash::Rendition::Primary;
        let down = Some("memory: judge DOWN — writes will be HELD (read timeout)");

        let roomy = banner_lines(90, 30, &theme, rendition, down);
        assert_eq!(
            roomy.len(),
            crate::splash::ART_HEIGHT + 1,
            "the art plus exactly one fact row"
        );
        let fact = banner_row_text(&roomy[crate::splash::ART_HEIGHT]);
        assert!(fact.contains("judge DOWN"), "{fact}");
        assert!(fact.contains("HELD"), "the consequence is named: {fact}");

        // The compact mark keeps its fact row too — a narrow terminal is where the warning matters
        // most, since the operator cannot widen the frame to see more.
        let narrow = banner_lines(
            crate::splash::ART_MIN_WIDTH - 1,
            24,
            &theme,
            rendition,
            down,
        );
        assert_eq!(narrow.len(), 2, "wordmark plus the fact row");
        assert_eq!(banner_row_text(&narrow[0]), crate::splash::COMPACT);
        assert!(banner_row_text(&narrow[1]).contains("judge DOWN"));

        // A healthy session's banner is byte-identical: no fact row is added.
        assert_eq!(
            banner_lines(90, 30, &theme, rendition, None).len(),
            crate::splash::ART_HEIGHT
        );
        // An empty string is the same as absent, so a caller need not filter.
        assert_eq!(
            banner_lines(90, 30, &theme, rendition, Some("  ")).len(),
            crate::splash::ART_HEIGHT
        );
    }

    /// #493/#773: the startup mark must READ as JACK, not the top half of it. The old `banner_lines`
    /// kept only the first three rows of a six-row ANSI-Shadow font — exactly the rows where every
    /// letter is still open — so the operator saw a mark cut off at the bottom. This pins the mark AS
    /// THE DRAW PATH RENDERS IT at 120x40 (the acceptance window): every row of the art, bottoms
    /// closed. A helper-only assertion could not catch a layout or masking regression; this reads the
    /// `TestBackend` frame the operator would see before the first turn.
    #[test]
    fn the_startup_mark_is_the_whole_art_at_120x40() {
        let ui = TuiUi::new(TestBackend::new(120, 40));
        let frame = frame(&ui);
        let rows: Vec<&str> = frame
            .lines()
            .take(crate::splash::ART_HEIGHT)
            .map(str::trim_end)
            .collect();
        let want = [
            "            \u{2591}\u{2591}\u{2591}      \u{2591}\u{2591}\u{2591}\u{2591}\u{2591}         \u{2591}\u{2591}\u{2591}\u{2591}\u{2591}       \u{2591}\u{2591}                         \u{258c}",
            "           \u{2591}\u{2588}\u{2588}\u{2593}::   \u{2591}\u{2593}   \u{2593}\u{2591}:      \u{2591}\u{2593} ::\u{2593}\u{2591}:     \u{2593}\u{2593}::  \u{2591}\u{2591}\u{2591}   \u{2580}    \u{258c}    \u{2580}     \u{2584}",
            "            \u{2593}\u{2592}\u{2593}::   \u{2593}\u{2593}   \u{2593}\u{2593}::     \u{2593}\u{2593}::   ::    \u{2593}\u{2593}::\u{2591}\u{2591}\u{2588}\u{2593}::\u{2584}     \u{2584}      \u{2584}",
            "            \u{2593}\u{2588}\u{2593}::   \u{2593}\u{2592}\u{2591}\u{2591}\u{2591}\u{2588}\u{2593}::     \u{2593}\u{2593}::         \u{2593}\u{2592}\u{2591}\u{2591}\u{2592}\u{2588}\u{2593}:\u{2580}:       \u{258c}      \u{258c}   \u{2580}",
            "            \u{2593}\u{2588}\u{2593}::   \u{2593}\u{2593}:::\u{2593}\u{2593}::     \u{2593}\u{2593}::         \u{2593}\u{2593}::\u{2593}\u{2593}\u{2584}\u{2591}:         \u{2580}    \u{2580}",
            "      \u{2591}\u{2591}    \u{2593}\u{2593}\u{2593}::   \u{2593}\u{2593}:: \u{2593}\u{2593}::     \u{2593}\u{2593}:: \u{2591}\u{2591}      \u{2593}\u{2593}::\u{2584} \u{2593}\u{2593}\u{2591}:",
            "      \u{2593}\u{2593}\u{2591}\u{2591}\u{2584}\u{2591}\u{2593} :::   \u{2593}\u{2593}\u{2591}\u{2591}  \u{2593}\u{2591}:      \u{2593}\u{2591}\u{2591}\u{2591}\u{2593} ::   \u{2584}\u{2593}\u{2593}::    :::",
            "    \u{2584}   :::\u{2584}:::       ::::  ::       :::::     \u{2580} ::",
            "     \u{2580}     \u{2580}                                    \u{2584}",
        ];
        assert_eq!(
            rows, want,
            "the 120x40 banner is not the whole art:\n{frame}"
        );
    }

    /// #145: a normal end of turn draws no footer at all; an abnormal one draws plain English.
    #[tokio::test]
    async fn footer_hides_the_wire_stop_reason() {
        use crate::StopReason as SR;
        assert_eq!(SR::EndTurn.footer(), None);
        assert_eq!(SR::ToolUse.footer(), None);
        for (reason, label) in [
            (SR::MaxTokens, "output limit reached"),
            (SR::StopSequence, "halted early"),
            (SR::Interrupted, "cancelled"),
            (SR::Error, "failed"),
        ] {
            assert_eq!(reason.footer(), Some(label));
        }
    }

    /// #295 U3, one layer out: a *child* that failed used to close with a bare `failed` in the
    /// per-agent header, exactly the defect #290 fixed for the lead's status row. The join has
    /// always known the reason (`subagent_error` renders it) but passed only `run.is_ok()`, so
    /// the header had nothing to draw. This is the witness that the reason now crosses the seam
    /// and reaches the rendered grid — and that a child with no reason still reads `failed`,
    /// so nothing is manufactured where the join had nothing to give.
    #[tokio::test]
    async fn a_failed_childs_reason_reaches_its_header() {
        // Wide enough that the header is not clipped: the assertion below is about WHAT the row
        // says, and a narrow terminal would truncate the sentence and fail for the wrong reason.
        let ui = TuiUi::new(TestBackend::new(200, 10));
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-fail".into(),
            kind: "Explore".into(),
            label: "audit".into(),
        })
        .await;

        // Half 1: no reason captured — the old behaviour must survive byte-identically.
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-fail".into(),
            ok: false,
            detail: None,
        })
        .await;
        ui.enter_agent("spawn-fail");
        let bare = frame(&ui);
        assert!(
            bare.contains("failed"),
            "a child with no captured reason still reads `failed`:\n{bare}"
        );

        // Half 2: a reason — the header must name the cause, not the verdict word. A fresh ui so
        // the second event cannot be confused with the first.
        let ui = TuiUi::new(TestBackend::new(200, 10));
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-fail".into(),
            kind: "Explore".into(),
            label: "audit".into(),
        })
        .await;
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-fail".into(),
            ok: false,
            detail: Some("HTTP 504 gateway timeout".into()),
        })
        .await;
        ui.enter_agent("spawn-fail");
        let explained = frame(&ui);
        assert!(
            explained.contains("HTTP 504 gateway timeout"),
            "the join's reason did not reach the child's header:\n{explained}"
        );
        assert!(
            !explained.contains("failed"),
            "the bare `failed` must not be drawn when the cause is known:\n{explained}"
        );
        witness(
            "WITNESS #295 U3 (child): agent header carries the join's reason; \
             bare_failed_replaced=true",
        );
    }

    /// #290: a `TurnFinished` carrying the specific cause draws THAT sentence, not the generic
    /// `failed` label — the exact defect the dogfood report measured. The line below is the
    /// executed witness that the cause reached the rendered grid, not merely a data field.
    #[tokio::test]
    async fn the_failure_detail_reaches_the_status_row() {
        let ui = TuiUi::new(TestBackend::new(90, 8));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::TurnFinished {
            turn: 1,
            stop_reason: crate::StopReason::Error,
            detail: Some("the model asked to use a tool but its tool call did not arrive".into()),
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("the model asked to use a tool but its tool call did not arrive"),
            "the specific cause did not reach the status row:\n{text}"
        );
        assert!(
            !text.contains("failed"),
            "the bare `failed` label must not be drawn when a cause is known:\n{text}"
        );
        witness("WITNESS #290 A: status row carries the cause; footer_no_longer_bare_failed=true");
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
        // #12: mid-turn the bottom row is the live spinner row, not the old `turn N` label. The
        // verb is `spinner_verb(1)` (T-32) and the elapsed column follows it (grid 1).
        assert!(
            text.contains("Thinking\u{2026}"),
            "working row / verb missing: \n{text}"
        );
    }

    /// #437 — a foreground command must keep the clock counting and the verb honest.
    ///
    /// The defect: a foreground Bash emits NOTHING between `ToolCallStarted` and
    /// `ToolCallFinished`, and the renderer is event-driven (it owns no timer), so the row was
    /// repainted only when the command returned. The field log is `Thinking… 50m36s` unchanged for
    /// six minutes over a live child: the elapsed cell never recomputed, and the verb — chosen once
    /// per turn from the turn id — described a model that was in fact idle.
    ///
    /// Deterministic, no sleeps, and isolated: the test drives the renderer's OWN clock pin
    /// (`elapsed_pin`, compiled into test builds only) rather than the process-global
    /// [`ELAPSED_ENV`], so a parallel test's frame cannot show this test's figure. The assertion
    /// reads the frame the renderer ACTUALLY painted (`painted`, not `frame`), so a redraw caused
    /// only by the assertion cannot mask a frozen row.
    ///
    /// Why it fails on the pre-fix code — the two halves fail for two independent reasons, so
    /// reverting either alone still reds the test:
    ///
    /// * Verb: `UiEvent::ToolCallStarted` was the no-op arm `ToolCallStarted { .. } => {}`, so no
    ///   state recorded that a call was executing. `Row::working` drew `spinner_verb(1)`, which is
    ///   `Thinking`, for the whole turn. The first assertion fails: `Running…` is absent and the
    ///   negated one fails too, because the painted row DOES contain `Thinking…`.
    /// * Clock: `elapsed_ms` was refreshed only inside `draw()`, and a foreground command emits no
    ///   event between start and finish — so the only draw between them was `ToolCallStarted`'s
    ///   own. With `tick()` a no-op (or absent), the buffer `painted` reads still holds that
    ///   frame, i.e. `50m36s`; the per-tick assertion `must read 50m37s` fails on the first tick
    ///   because the cell never moved. That is the freeze the issue reports, reproduced.
    #[tokio::test]
    async fn a_foreground_command_keeps_the_clock_and_names_the_command() {
        let ui = TuiUi::new(TestBackend::new(70, 8));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // `spinner_verb(1)` is "Thinking" — the exact verb the issue saw over a live child. The
        // pin starts at the issue's own `50m36s`.
        *ui.elapsed_pin.lock().unwrap() = Some(3_036_000);
        ui.emit(UiEvent::ToolCallStarted {
            call_id: "fg-1".into(),
        })
        .await;

        // The command is running: the row names it, not the model.
        let running = painted(&ui);
        assert!(
            running.contains("Running\u{2026}"),
            "a foreground command must be named as running: \n{running}"
        );
        assert!(
            !running.contains("Thinking\u{2026}"),
            "the model is not thinking while its command runs: \n{running}"
        );

        // Several ticks later the elapsed column has ADVANCED. Each tick moves the pin and
        // repaints exactly as the driver's turn loop does — with no `ToolCallFinished` in between,
        // which is the whole point of the issue. Each expected label is one whole second later, so
        // the assertion is that the CELL MOVED on every tick, not merely that some later frame
        // differs from the frozen one.
        let mut seen = Vec::new();
        for (ms, label) in [
            (3_037_500u64, "50m37s"),
            (3_039_000, "50m39s"),
            (3_120_000, "52m00s"),
        ] {
            *ui.elapsed_pin.lock().unwrap() = Some(ms);
            ui.tick();
            let painted = painted(&ui);
            assert!(
                painted.contains(label),
                "at {ms} ms the elapsed cell must read {label}: \n{painted}"
            );
            seen.push(painted);
        }
        let last = seen.last().unwrap();
        assert!(
            !last.contains("50m36s"),
            "the frozen 50m36s figure must have moved: \n{last}"
        );
        // The verb did NOT flicker back to the per-turn one during any tick (T-32 stability, kept).
        for (i, f) in seen.iter().enumerate() {
            assert!(
                f.contains("Running\u{2026}") && !f.contains("Thinking\u{2026}"),
                "tick {i} must stay on the tool verb: \n{f}"
            );
        }

        // The command returns: the turn's own verb is restored.
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "fg-1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "done".into(),
                data: None,
            },
        })
        .await;
        let done = painted(&ui);
        assert!(
            done.contains("Thinking\u{2026}"),
            "the turn's own verb returns once the command finished: \n{done}"
        );
        assert!(
            !ui.tool_in_flight(),
            "no call is in flight after the finish"
        );
    }

    /// #12 grid 1/idle — the bottom row's three states, in precedence order. Idle draws the keymap
    /// hints (never the working row); a turn in flight draws `Row::working`; once a stop label is
    /// set (TurnFinished) it wins over the row. A pushed token count is drawn from the SAME clock as
    /// the elapsed column, so the row can say `N tok` and `tok/s` without contradicting itself.
    #[tokio::test]
    async fn status_row_is_idle_then_working_then_the_stop_label() {
        let ui = TuiUi::new(TestBackend::new(70, 8));
        // Idle: the key hints (from `composer_hints`), never a spinner verb.
        let idle = frame(&ui);
        assert!(idle.contains("cmds"), "idle hints missing:\n{idle}");
        assert!(
            !idle.contains("Working\u{2026}") && !idle.contains("Thinking\u{2026}"),
            "idle row must not show a verb:\n{idle}"
        );
        // In flight: the spinner row for `turn 0` (`spinner_verb(0)` = "Working").
        ui.emit(UiEvent::TurnStarted { turn: 0 }).await;
        assert!(
            frame(&ui).contains("Working\u{2026}"),
            "working row missing after TurnStarted"
        );
        // A pushed live metric: under 30 s the row stays the verb alone (#295-U2 reveal rule), so
        // the pushed count must change nothing on the line yet — no flicker of numbers.
        ui.set_working(Some((
            0,
            TurnMetrics {
                elapsed_ms: 0,
                input_tokens: 0,
                output_tokens: 40,
                time_to_first_token_ms: None,
                last_token_at_ms: Some(0),
                context_used_pct: None,
            },
        )));
        let working = frame(&ui);
        assert!(
            !working.contains("↓") && !working.contains("40 tokens"),
            "no token estimate before 30 s:\n{working}"
        );
        // The stop label out-ranks the row.
        ui.emit(UiEvent::TurnFinished {
            turn: 0,
            stop_reason: crate::StopReason::Interrupted,
            detail: None,
        })
        .await;
        let stopped = frame(&ui);
        assert!(
            stopped.contains("cancelled"),
            "stop label missing:\n{stopped}"
        );
        assert!(
            !stopped.contains("Working\u{2026}"),
            "the working row must yield to the stop label:\n{stopped}"
        );
    }

    /// #433 — the live row ends with the CORE's loop, not with the caller's finish event.
    ///
    /// `TurnFinished` can only be emitted once the caller has persisted the reply — and, before
    /// that, once the §13 turn-end memory write has returned from a **synchronous** SAGE call. A
    /// renderer waiting for it keeps `Working… · esc to interrupt` on screen while nothing runs
    /// (field: `Writing… 170m`, the debug trace stopped at the memory commit). `TurnSettled`
    /// clears the row on its own; a settle for a DIFFERENT turn must leave the live row alone.
    #[tokio::test]
    async fn turn_settled_clears_the_live_row_before_the_finish_event() {
        let ui = TuiUi::new(TestBackend::new(70, 8));
        ui.emit(UiEvent::TurnStarted { turn: 0 }).await;
        assert!(
            frame(&ui).contains("Working\u{2026}"),
            "working row missing after TurnStarted:\n{}",
            frame(&ui)
        );
        // A settle that names another turn is stale, not this turn's: the row stays.
        ui.emit(UiEvent::TurnSettled { turn: 7 }).await;
        assert!(
            frame(&ui).contains("Working\u{2026}"),
            "a stale settle must not clear a newer turn's row:\n{}",
            frame(&ui)
        );
        ui.emit(UiEvent::TurnSettled { turn: 0 }).await;
        let settled = frame(&ui);
        assert!(
            !settled.contains("Working\u{2026}") && !settled.contains("esc to interrupt"),
            "the core's settle must end the live row (and its interrupt chord):\n{settled}"
        );
        assert!(
            settled.contains("cmds"),
            "the idle hints must be back once the turn settled:\n{settled}"
        );
    }

    /// #295 U4 — the bottom chrome names runtime state in words instead of a bare wire token, says
    /// which key changes that mode, and a running turn advertises the key that interrupts it.
    ///
    /// The two clauses that used to sit here — that no background-work count is drawn because the
    /// process has no in-flight source for one, and that no `ctrl+t` hint is drawn because nothing
    /// in the composer binds it — were true when U4 landed and are not any more. Both counts now
    /// have a live source and are drawn: `MonitorsChanged` feeds the monitor count from
    /// `MonitorRelay::with_on_change` (`crates/jack-cli/src/interactive.rs:1009-1012`) and
    /// `BackgroundTasksChanged` feeds the detached-child count from `live_background()`
    /// (`:1391-1398`), pushed onto the row by `push_monitors` / `push_background_tasks`
    /// (`crates/jack-tui/src/status.rs:604`, `:618`) as ` · N monitors` and ` · N background task(s)`.
    /// The idle row names both toggles, each derived from the live keymap and each suppressed when
    /// it would open nothing: `ctrl+t tasks` when `task_count() > 0`, `ctrl+b bg` when
    /// `background_task_count() > 0` (`crates/jack-tui/src/tui.rs:4947-4971`).
    ///
    /// What this test grades is the part of U4 that is still only asserted here — the worded mode
    /// and the interrupt key. The counts are graded by `the_live_row_names_live_background_tasks`
    /// and by the monitor row unit in `status.rs`; this test keeps them out of scope rather than
    /// re-asserting them.
    #[tokio::test]
    async fn footer_names_the_mode_and_the_interrupt_key() {
        let ui = TuiUi::new(TestBackend::new(80, 8));
        let idle = frame(&ui);
        assert!(
            idle.contains("default permissions"),
            "idle footer must name the permission mode in words:\n{idle}"
        );
        assert!(
            idle.contains("shift+\u{21e5} mode"),
            "idle footer must advertise the mode-cycle key:\n{idle}"
        );
        assert!(
            !idle.contains("esc to interrupt"),
            "the interrupt hint belongs to a running turn only:\n{idle}"
        );
        ui.emit(UiEvent::TurnStarted { turn: 3 }).await;
        let busy = frame(&ui);
        assert!(
            busy.contains("esc to interrupt"),
            "busy footer must say how to interrupt the running turn:\n{busy}"
        );
        witness(
            "WITNESS #295-U4: idle_mode=\"default permissions\"; \
             idle_mode_key=\"shift+tab\"; busy_interrupt=\"esc to interrupt\"; \
             background_count_source=BackgroundTasksChanged+MonitorsChanged \
             (status.rs push_background_tasks/push_monitors); \
             ctrl_t_source=keymap ComposerKey::ToggleTaskList, drawn when task_count()>0",
        );
    }

    /// #295-U2 — the render half: a provider usage frame reaches the ONE live status row's metrics
    /// and counts as token activity for the stall cue. The test drives the same `UiEvent` the
    /// runner's observer pushes, so the seam under test is the renderer's `emit`; the reveal and
    /// stall rendering are pinned by the `status.rs` row units.
    #[tokio::test]
    async fn a_usage_frame_feeds_the_live_status_row() {
        let ui = TuiUi::new(TestBackend::new(80, 8));
        ui.emit(UiEvent::TurnStarted { turn: 0 }).await;
        ui.emit(UiEvent::UsageUpdated {
            turn: 0,
            input_tokens: 26_850,
            output_tokens: 3,
        })
        .await;
        {
            let working = ui.working.lock().unwrap();
            let (turn, metrics) = working.expect("a live turn is in flight");
            assert_eq!(turn, 0);
            assert_eq!(metrics.input_tokens, 26_850);
            assert_eq!(metrics.output_tokens, 3);
            assert!(
                metrics.last_token_at_ms.is_some(),
                "a completion-count increase is token activity for the stall cue"
            );
        }
        let text = frame(&ui);
        let row = text
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{text}"));
        assert!(!row.contains("↓"), "no token estimate before 30 s: {row:?}");
        // A usage frame for a turn that is no longer in flight must not revive the row.
        ui.emit(UiEvent::TurnFinished {
            turn: 0,
            stop_reason: crate::StopReason::EndTurn,
            detail: None,
        })
        .await;
        ui.emit(UiEvent::UsageUpdated {
            turn: 7,
            input_tokens: 1,
            output_tokens: 1,
        })
        .await;
        let after = frame(&ui);
        assert!(
            !after.contains("Working\u{2026}"),
            "a stale usage frame must not resurrect the row:\n{after}"
        );
        // Witness for the CI trace: libtest hides the print macros for a PASSING test, so this
        // writes the rendered row to fd 2 directly (see `witness` above).
        witness(&format!(
            "WITNESS #295-U2 usage=in:26850,out:3 stored=true; row={row:?}"
        ));
    }

    /// #295-U2 (step 2): the live row carries the **prompt** count as well as the completion
    /// count, so the operator can see the in/out pair without leaving the pane.
    ///
    /// The pre-fix row named only `↓ N tokens`; the metrics already carried `input_tokens` and
    /// nothing drew it. This gate pins the rendered line at the two shapes that matter: both
    /// sides known, and the prompt side alone (a turn whose completion count has not arrived
    /// must not invent a `↓ 0`).
    ///
    /// The reveal threshold is driven through the renderer's OWN clock pin (`elapsed_pin`),
    /// not by pushing `elapsed_ms`: `draw` recomputes that field from `turn_started` on every
    /// frame (#437), so a pushed figure is discarded and the row would stay under 30 s. Using
    /// the per-instance pin (rather than the process-global [`ELAPSED_ENV`]) keeps a parallel
    /// test's frame from showing this test's number.
    #[tokio::test]
    async fn the_live_row_names_prompt_tokens_beside_completion_tokens() {
        let ui = TuiUi::new(TestBackend::new(90, 8));
        ui.emit(UiEvent::TurnStarted { turn: 0 }).await;
        *ui.elapsed_pin.lock().unwrap() = Some(31_000);
        let metrics = |input: u64, output: u64| {
            (
                0,
                TurnMetrics {
                    input_tokens: input,
                    output_tokens: output,
                    time_to_first_token_ms: Some(300),
                    last_token_at_ms: Some(30_900),
                    ..TurnMetrics::default()
                },
            )
        };

        // Both sides reported: the pair, prompt first.
        ui.set_working(Some(metrics(12_100, 26_850)));
        let both = painted(&ui);
        let row = both
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{both}"));
        assert!(
            row.contains("\u{2191} 12.1k / \u{2193} 26.9k tokens"),
            "the live row must name the prompt count beside the completion count (#295 U2):\
             \n{row:?}"
        );

        // Only the prompt count is known: still named, with no invented completion figure.
        ui.set_working(Some(metrics(8_200, 0)));
        let only_in = painted(&ui);
        let row = only_in
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{only_in}"));
        assert!(
            row.contains("\u{2191} 8.2k tokens"),
            "a prompt-only row must still name its input (#295 U2):\n{row:?}"
        );
        assert!(
            !row.contains("\u{2193}"),
            "no invented completion count (#295 U2):\n{row:?}"
        );

        // Witness for the CI trace (libtest hides prints for a PASSING test).
        witness(&format!("WITNESS #295-U2-pair: row_in_only={row:?}"));
    }

    /// #295 gap 2: the live status row names how many **detached** children are still running, and
    /// an ordinary session's frame stays byte-identical at `0`.
    ///
    /// The figure is the task registry's, pushed by the runner as `BackgroundTasksChanged`. Before
    /// this, a background shell or subagent drew its start event and then nothing until it
    /// reported, so the operator could not tell whether anything was still running off the turn.
    /// The silence arm is the load-bearing half: every existing frame must stay unchanged.
    #[tokio::test]
    async fn the_live_row_names_live_background_tasks() {
        let ui = TuiUi::new(TestBackend::new(90, 8));
        ui.emit(UiEvent::TurnStarted { turn: 0 }).await;
        *ui.elapsed_pin.lock().unwrap() = Some(31_000);
        ui.set_working(Some((
            0,
            TurnMetrics {
                input_tokens: 1_000,
                output_tokens: 500,
                ..TurnMetrics::default()
            },
        )));

        // Silence at 0: no count, no stray separator for a session with nothing detached.
        let none = painted(&ui);
        let row = none
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{none}"));
        assert!(
            !row.contains("background"),
            "a session with no detached children draws no count (#295 gap 2):\n{row:?}"
        );

        // Two live detached children: the count is named on the working row.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 2,
            rows: Vec::new(),
        })
        .await;
        let two = painted(&ui);
        let row = two
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{two}"));
        assert!(
            row.contains("2 background tasks"),
            "the live row must name live background tasks (#295 gap 2):\n{row:?}"
        );
        let row_two = row.to_string();

        // One reads singular, not `1 background tasks`.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: Vec::new(),
        })
        .await;
        let one = painted(&ui);
        let row = one
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{one}"));
        assert!(
            row.contains("1 background task"),
            "one reads singular (#295 gap 2):\n{row:?}"
        );
        assert!(
            !row.contains("1 background tasks"),
            "no plural for one (#295 gap 2):\n{row:?}"
        );

        // The last child finishing clears the figure — the row must go back to how it was.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 0,
            rows: Vec::new(),
        })
        .await;
        let cleared = painted(&ui);
        let row = cleared
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{cleared}"));
        assert!(
            !row.contains("background"),
            "a cleared count disappears (#295 gap 2):\n{row:?}"
        );

        // Witness for the CI trace (libtest hides prints for a PASSING test).
        witness(&format!("WITNESS #295-gap2: row_two={row_two:?}"));
    }

    /// #295 gap 5: the header names how much history the last request **folded away** — the oldest
    /// turns stay on disk but no longer ride the request — and an unfolded session's header stays
    /// byte-identical.
    ///
    /// The figure is the core's, pushed as `HistoryFolded` once per model call after the request
    /// was shaped. Before this, a folded session painted exactly like a short one: the transcript
    /// pane held every row while the model had stopped being shown the oldest of them, so the
    /// operator could not see that context had silently been dropped. The byte-identical arm is
    /// the load-bearing half — every frame recorded before this change must still match.
    #[tokio::test]
    async fn the_header_names_history_folded_from_the_request() {
        // Wide enough that the header plus its figure stays on ONE row: the figure names a count
        // and the words around it, so a narrow frame would wrap and the `find` below would match a
        // truncated line — a pass or a fail that says nothing about the figure.
        let ui = TuiUi::new(TestBackend::new(120, 12));
        ui.set_header("jack \u{b7} test-model \u{b7} main");

        // Silence at 0: a session that never folded renders exactly as it did before this change.
        let none = painted(&ui);
        assert!(
            !none.contains("folded"),
            "a full-history request draws no figure (#295 gap 5):\n{none}"
        );

        // A folded request: the header says how many earlier messages the model is not shown.
        ui.emit(UiEvent::HistoryFolded { older: 42 }).await;
        let folded = painted(&ui);
        let header = folded
            .lines()
            .find(|line| line.contains("folded"))
            .unwrap_or_else(|| panic!("no folded-history figure painted (#295 gap 5):\n{folded}"))
            .to_string();
        assert!(
            header.contains("42 earlier messages \u{2014} kept on disk, folded on the wire"),
            "the header must name the folded history (#295 gap 5):\n{header:?}"
        );
        assert!(
            header.contains("test-model"),
            "the figure rides the header, not a row of its own (#295 gap 5):\n{header:?}"
        );

        // Back to a full-history request: the figure goes away with it, byte-identically.
        ui.emit(UiEvent::HistoryFolded { older: 0 }).await;
        let cleared = painted(&ui);
        assert_eq!(
            cleared, none,
            "a request carrying the full history restores the unfolded header exactly (#295 gap 5)"
        );

        // Witness for the CI trace (libtest hides prints for a PASSING test).
        witness(&format!("WITNESS #295-gap5: header={header:?}"));
    }

    /// #431 (T2-5): the live row paints the context **used percentage** the statusline payload
    /// defines, once a declared window and a usage frame are both known — and paints nothing when
    /// either is unknown (never a fabricated `0%`).
    #[tokio::test]
    async fn the_live_row_paints_the_context_percentage_when_a_window_is_declared() {
        let ui = TuiUi::new(TestBackend::new(80, 8));
        ui.set_context_window(Some(200_000));
        ui.emit(UiEvent::TurnStarted { turn: 0 }).await;
        ui.emit(UiEvent::UsageUpdated {
            turn: 0,
            input_tokens: 100_000,
            output_tokens: 3,
        })
        .await;
        {
            let working = ui.working.lock().unwrap();
            let (_, metrics) = working.expect("a live turn is in flight");
            assert_eq!(metrics.context_used_pct, Some(50.0), "100k of 200k");
        }
        let text = frame(&ui);
        let row = text
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap_or_else(|| panic!("live status row missing:\n{text}"));
        assert!(row.contains("ctx 50%"), "context pct missing: {row:?}");

        // Unknown window ⇒ no percentage at all, even with real token accounting.
        let unknown = TuiUi::new(TestBackend::new(80, 8));
        unknown.emit(UiEvent::TurnStarted { turn: 0 }).await;
        unknown
            .emit(UiEvent::UsageUpdated {
                turn: 0,
                input_tokens: 100_000,
                output_tokens: 3,
            })
            .await;
        let text2 = frame(&unknown);
        let row2 = text2
            .lines()
            .find(|line| line.contains("Working\u{2026}"))
            .unwrap();
        assert!(
            !row2.contains("ctx"),
            "unknown window must paint nothing: {row2:?}"
        );
        witness(&format!(
            "WITNESS #431 ctx_window=200000,in=100000,used=50%; declared_row={row:?}; undeclared_row={row2:?}"
        ));
    }

    /// #12 grid 3 — the same `Row` rendered under two themes: every span takes the colour its
    /// segment's token resolves to, and the two renders differ **exactly** on the overridden tokens.
    #[test]
    fn the_same_row_renders_under_two_themes() {
        let row = Row::working(
            1,
            TurnMetrics {
                elapsed_ms: 2100,
                input_tokens: 0,
                output_tokens: 5,
                time_to_first_token_ms: None,
                last_token_at_ms: Some(2000),
                context_used_pct: None,
            },
            Some("esc to interrupt"),
        );
        let dark = Theme::dark();
        let alt = Theme::new(
            "alt",
            &[
                (Token::SpinnerGlyph, crate::theme::Rgb::new(1, 2, 3)),
                (Token::Hint, crate::theme::Rgb::new(4, 5, 6)),
            ],
        );
        let a = row_spans(&row, &dark);
        let b = row_spans(&row, &alt);
        let segs = row.segments();
        assert_eq!(a.len(), segs.len());
        assert_eq!(a.len(), b.len());
        for (i, seg) in segs.iter().enumerate() {
            // The text is identical across themes…
            assert_eq!(a[i].content, b[i].content);
            // …and each span is drawn in the colour its token resolves to — unless #766 gave the
            // segment a literal shade, which is a position on the spinner's ramp and so the same
            // indexed colour under BOTH themes. A shade therefore resolves to itself on both
            // sides; anything else resolves through the theme being rendered, which is the whole
            // point of the leg: an overridden token must differ, and only an overridden token may.
            let want = |theme: &Theme| match seg.shade {
                Some(shade) => ratatui::style::Color::Indexed(shade),
                None => theme.resolve(seg.token),
            };
            assert_eq!(a[i].style.fg, Some(want(&dark)));
            assert_eq!(b[i].style.fg, Some(want(&alt)));
            // The two renders differ on a span **iff** that segment's token was overridden, and
            // never on a shaded one (the shade outranks the theme by design).
            let changed = a[i].style.fg != b[i].style.fg;
            assert_eq!(
                changed,
                seg.shade.is_none()
                    && (seg.token == Token::SpinnerGlyph || seg.token == Token::Hint),
                "span {i} (token {:?}, shade {:?}) mismatch",
                seg.token,
                seg.shade
            );
        }
    }

    /// T-18 (spec §4.2/§13.4): while streaming, the tail is clipped to its **last complete line** —
    /// the partial final line is hidden so the wrapped tail cannot re-wrap mid-word; on
    /// `AssistantTextDone` the whole message is drawn (the committed transcript keeps every line).
    /// A single line with no newline yet is NOT hidden (nothing complete to clip against; #229).
    #[tokio::test]
    async fn streaming_tail_is_clipped_to_its_last_complete_line() {
        let ui = TuiUi::new(TestBackend::new(80, 12));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // A COMPLETE line, then a partial one still being formed.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "HEAD_LINE_AAA\nTAIL_BBB".into(),
        })
        .await;
        let mid = frame(&ui);
        assert!(
            mid.contains("HEAD_LINE_AAA"),
            "the complete line must show while streaming: \n{mid}"
        );
        assert!(
            !mid.contains("TAIL_BBB"),
            "the partial final line must be hidden while streaming (T-18): \n{mid}"
        );
        // The partial line completes, then the turn ends — the whole message is committed.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "_CCC\n".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let done = frame(&ui);
        assert!(
            done.contains("TAIL_BBB_CCC"),
            "the completed line must appear once committed (T-18): \n{done}"
        );
        // A single line with no interior newline is never hidden — it cannot re-wrap.
        let ui2 = TuiUi::new(TestBackend::new(80, 12));
        ui2.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui2.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "SOLO_LINE_DDD".into(),
        })
        .await;
        assert!(
            frame(&ui2).contains("SOLO_LINE_DDD"),
            "a newline-less in-progress line must show (the #229 streaming case)"
        );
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
        // #319: a finished call is one badge line — the command, its verdict and a figure.
        assert!(text.contains("$ echo hi"), "frame=\n{text}");
        assert!(text.contains("\u{2714} ok"), "frame=\n{text}");
        assert!(text.contains("1 lines"), "frame=\n{text}");
        assert!(text.contains("[note] a note"), "frame=\n{text}");
    }

    /// #685: N notices from ONE source collapse onto a single counted row, and the pane holds one
    /// row rather than N. The issue's first acceptance gate.
    #[tokio::test]
    async fn repeated_monitor_notices_collapse_to_one_grouped_row() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        // The exact shape `monitor_relay::render` emits for a poll window.
        for i in 1..=7 {
            ui.emit(UiEvent::Notice {
                level: crate::NoticeLevel::Info,
                message: format!(
                    "[monitor \"tail the log\" output] full output: /var/log/m{i}.log"
                ),
            })
            .await;
        }
        let text = frame(&ui);
        assert!(
            text.contains("[note] monitor tail the log: 7 updates"),
            "seven reports from one monitor must be one counted row; frame=\n{text}"
        );
        assert_eq!(
            ui.transcript.lock().unwrap().len(),
            1,
            "the group must rewrite ONE transcript row, not append seven"
        );
    }

    /// A different source is a different row: grouping must not weld two monitors together.
    #[tokio::test]
    async fn a_second_monitor_gets_its_own_row() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        for message in [
            "[monitor \"watch a\" output] full output: /var/log/a.log",
            "[monitor \"watch a\" output] full output: /var/log/a.log",
            "[monitor \"watch b\" output] full output: /var/log/b.log",
        ] {
            ui.emit(UiEvent::Notice {
                level: crate::NoticeLevel::Info,
                message: message.into(),
            })
            .await;
        }
        assert_eq!(
            ui.transcript.lock().unwrap().len(),
            2,
            "one row per source, however many reports each makes"
        );
    }

    /// #835: an over-long status message SCROLLS, so the tail the edge used to cut is reachable,
    /// and then returns to its head. The example in the issue is exactly this shape: the sentence
    /// whose last words were lost to a bare clip.
    ///
    /// The window is asserted through a real frame, not the helper, so a regression in the row
    /// assembly (which is where the clip lived) fails here rather than only in the pure function.
    #[tokio::test]
    async fn an_over_long_notice_scrolls_to_its_tail_and_back() {
        // 40 columns: `notice::shorten` keeps the text well past the bar, so it must overflow.
        let ui = TuiUi::new(TestBackend::new(40, 20));
        let message = "the model's reply was unusable and its retry was unusable too; TAILWORD";
        ui.set_live_notice(Some(message));
        let width = ui.pane_width() as usize;
        assert!(
            ui.marquee_overflows(width),
            "the notice must overflow a {width}-column bar for this test to mean anything"
        );

        let head_line = status_of(&ui);
        assert!(
            head_line.contains("the model's reply"),
            "the marquee must START at the head; line=\n{head_line}"
        );
        assert!(
            !head_line.contains("TAILWORD"),
            "the tail cannot already be visible at frame 0; line=\n{head_line}"
        );

        // Walk until the tail arrives. Scanned rather than counted off `pane_width`, because the
        // window is narrowed by the reserved leading context and a count from the bar width would
        // stop short of the end it is meant to reach.
        let len = message.chars().count();
        let leg = MARQUEE_HOLD_FRAMES as usize + len * MARQUEE_FRAMES_PER_COLUMN as usize;
        let mut tail_line = String::new();
        let mut reached = false;
        for _ in 0..leg {
            ui.marquee_tick();
            tail_line = status_of(&ui);
            if tail_line.contains("TAILWORD") {
                reached = true;
                break;
            }
        }
        assert!(
            reached,
            "after the scroll the tail must be readable; line=\n{tail_line}"
        );

        // The further hold plus the whole return leg brings it back — the ping-pong, not a one-way
        // slide. Also scanned: the frame count depends on the same narrowed window.
        let mut back_line = String::new();
        let mut returned = false;
        for _ in 0..leg * 2 {
            ui.marquee_tick();
            back_line = status_of(&ui);
            if back_line.contains("the model's reply") {
                returned = true;
                break;
            }
        }
        assert!(
            returned,
            "the marquee must return to the head, so a reader is never stranded at the tail; \
             line=\n{back_line}"
        );
        assert!(
            back_line.contains("the model's reply"),
            "the marquee must return to the head, so a reader is never stranded at the tail; \
             line=\n{back_line}"
        );
    }

    /// #835: a message that FITS never moves — no tick, no drift. Tested on the row the window
    /// would be applied to, since the overflow branch is chosen there.
    #[tokio::test]
    async fn a_fitting_notice_never_moves() {
        let ui = TuiUi::new(TestBackend::new(120, 20));
        ui.set_live_notice(Some("short status"));
        let first = status_of(&ui);
        assert!(first.contains("short status"), "line=\n{first}");
        assert!(
            !ui.marquee_overflows(ui.pane_width() as usize),
            "a fitting notice must report no overflow, so the driver draws no frames"
        );
        for _ in 0..200 {
            ui.marquee_tick();
        }
        assert_eq!(
            status_of(&ui),
            first,
            "a fitting message must render identically however many frames pass"
        );
    }

    /// #835 issue point 3: the row's LEADING CONTEXT stays put — only the message scrolls. The
    /// spinner and verb are how an operator knows the turn is still alive, so a scrolling notice
    /// that displaced them would trade one unreadable thing for another.
    #[tokio::test]
    async fn the_leading_context_stays_fixed_while_the_notice_scrolls() {
        let ui = TuiUi::new(TestBackend::new(40, 20));
        ui.set_working(Some((0, TurnMetrics::default())));
        let message = "the model's reply was unusable and its retry was unusable too; TAILWORD";
        ui.set_live_notice(Some(message));
        // An overflowing notice is drawn as `…slice… · <lead>`, so the fixed lead sits AFTER the
        // scrolling part and `split('·').next()` would read the message instead. The lead is
        // asserted whole: the verb, and a ` · ` between it and the slice. The spinner glyph rides
        // the lead's front and cycles every frame by design, so it is not pinned.
        let first = status_of(&ui);
        let verb = crate::status::SPINNER_VERBS
            .iter()
            .find(|v| first.contains(**v))
            .copied()
            .unwrap_or_else(|| panic!("the live verb must be on the row; line=\n{first}"));
        assert!(
            first.contains('\u{b7}'),
            "the notice and the lead must both be on the row; line=\n{first}"
        );
        for _ in 0..400 {
            ui.marquee_tick();
            let line = status_of(&ui);
            assert!(
                line.contains(verb),
                "the leading context must not scroll away; line=\n{line}"
            );
        }
    }

    /// #835 issue point 5: typing PAUSES the marquee, so the footer is never redrawn under the
    /// caret mid-edit. The driver's gate is `overflowing AND the composer is empty`; this holds the
    /// half of it that lives in the UI, at both widths the issue names.
    #[tokio::test]
    async fn typing_pauses_the_marquee_at_80_and_160_columns() {
        for cols in [80u16, 160] {
            let ui = TuiUi::new(TestBackend::new(cols, 20));
            // Deliberately longer than 160 columns: the bar at that width is a real case, and a
            // message that only overflows 80 would pass the narrow case and skip the wide one.
            let message = "the model's reply was unusable because it repeated itself without \
                           answering, and its retry was unusable in the same way, and the retry \
                           after that one was unusable too, so nothing usable ever came back";
            ui.set_live_notice(Some(message));
            let width = ui.pane_width() as usize;
            assert!(
                ui.marquee_overflows(width),
                "the notice must overflow {cols} columns for this case to mean anything"
            );
            let driving = |ui: &TuiUi<TestBackend>| {
                ui.marquee_overflows(ui.pane_width() as usize) && ui.composer_text().is_empty()
            };
            assert!(driving(&ui), "an idle composer lets the marquee run");
            ui.set_composer("half-typed");
            assert!(
                !driving(&ui),
                "typing must hold the marquee still at {cols} columns"
            );
            ui.set_composer("");
            assert!(driving(&ui), "clearing the line hands the row back");
        }
    }

    /// #835: the driver's OWN predicate. The tests above each check one input to the decision;
    /// this one is the decision, because that is what `interactive.rs` reads — a gate that let a
    /// frame through in a state above would animate regardless of what those tests say.
    ///
    /// Every hold is asserted positively AND negatively (the same ui runs once each side), so a
    /// gate that got stuck `false` fails here rather than passing by doing nothing.
    #[tokio::test]
    async fn the_driver_gate_stops_the_marquee_for_every_reason_to_hold_still() {
        let long = "the model's reply was unusable because it repeated itself without answering, \
                    and its retry was unusable in the same way, so nothing usable ever came back";
        let ui = TuiUi::new(TestBackend::new(80, 20));
        // No notice at all: nothing to scroll.
        assert!(!ui.marquee_scrolls(), "an empty row must not run frames");
        ui.set_live_notice(Some(long));
        assert!(
            ui.marquee_scrolls(),
            "an over-long notice on an idle row scrolls"
        );
        // A fitting notice takes the row back.
        ui.set_live_notice(Some("short status"));
        assert!(
            !ui.marquee_scrolls(),
            "a fitting notice must not run frames"
        );
        ui.set_live_notice(Some(long));
        // Typing: the row is never repainted under the caret.
        ui.set_composer("half-typed");
        assert!(!ui.marquee_scrolls(), "typing holds the marquee still");
        ui.set_composer("");
        assert!(ui.marquee_scrolls(), "clearing the line hands the row back");
        // An open panel owns the frame, so the row is not what the eye is on. The toggle is a
        // no-op on an empty list, so a todo is seeded first.
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "marquee-todo".into(),
            name: "TodoWrite".into(),
            input: serde_json::json!({
                "todos": [{"content": "T-one", "status": "in_progress", "activeForm": "a"}]
            }),
        })
        .await;
        assert_eq!(ui.task_count(), 1, "the todo was not captured");
        ui.toggle_task_list();
        assert!(
            ui.task_list_open(),
            "the panel opened for this case to mean anything"
        );
        assert!(
            !ui.marquee_scrolls(),
            "an open task list holds the marquee still"
        );
        ui.toggle_task_list();
        assert!(ui.marquee_scrolls(), "closing the panel hands the row back");
    }

    /// Opening the task list mid-turn pauses the marquee, so the driver cannot burn frames behind
    /// a full-frame panel that repaints the row itself.
    #[tokio::test]
    async fn the_footer_gate_is_not_a_constant() {
        // The SAME text, at two widths: it fits a wide bar and overflows a narrow one, so the gate
        // has to read the bar rather than return a fixed answer. A gate hard-wired `true` runs
        // frames for a string already on screen; one hard-wired `false` loses the tail.
        const TEXT: &str = "the model's reply was unusable and its retry was unusable too";
        let wide = TuiUi::new(TestBackend::new(200, 20));
        wide.set_live_notice(Some(TEXT));
        assert!(
            !wide.marquee_overflows(wide.pane_width() as usize),
            "the fixture must FIT at 200 columns or the wide half means nothing"
        );
        assert!(
            !wide.marquee_scrolls(),
            "a fitting notice must not run frames"
        );

        let narrow = TuiUi::new(TestBackend::new(40, 20));
        narrow.set_live_notice(Some(TEXT));
        assert!(
            narrow.marquee_overflows(narrow.pane_width() as usize),
            "the fixture must OVERFLOW at 40 columns or the narrow half means nothing"
        );
        assert!(
            narrow.marquee_scrolls(),
            "the same text that fits a wide bar must scroll on a narrow one"
        );
    }

    /// The issue's "show once each" for a child: its progress windows group, but the finish line
    /// is its own row, so the outcome cannot be absorbed into a count.
    #[tokio::test]
    async fn a_child_finish_never_collapses_into_its_progress_row() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        for message in [
            "[background subagent sub-1 (\"explore\") update]\nworking",
            "[background subagent sub-1 (\"explore\") update]\nstill working",
            "[background subagent sub-1 (\"explore\") completed]\ndone",
        ] {
            ui.emit(UiEvent::Notice {
                level: crate::NoticeLevel::Info,
                message: message.into(),
            })
            .await;
        }
        let rows = ui.transcript.lock().unwrap().len();
        assert_eq!(
            rows, 2,
            "windows group to one row, the finish keeps its own"
        );
        let text = frame(&ui);
        assert!(
            text.contains("completed"),
            "the outcome must stay visible, never a bare count; frame=\n{text}"
        );
    }

    /// #685: the default view carries no absolute path and no raw uuid — the second acceptance
    /// gate — while the path's own file name survives, so the row stays useful.
    #[tokio::test]
    async fn the_default_view_hides_paths_and_uuids() {
        let ui = TuiUi::new(TestBackend::new(120, 30));
        let uuid = "0a0fdec4-1111-2222-3333-444455556666";
        ui.emit(UiEvent::Notice {
            level: crate::NoticeLevel::Info,
            message: format!("monitor 1: log at /var/log/jack/monitor-1.log id {uuid}"),
        })
        .await;
        let text = frame(&ui);
        assert!(
            !text.contains("/var/log/jack"),
            "no absolute path in the default view; frame=\n{text}"
        );
        assert!(
            !text.contains(uuid),
            "no raw uuid in the default view; frame=\n{text}"
        );
        assert!(
            text.contains("monitor-1.log"),
            "the file name is the useful part and must survive; frame=\n{text}"
        );
        assert!(
            text.contains("<id>"),
            "the id becomes a placeholder, not nothing; frame=\n{text}"
        );
    }

    /// #685: nothing is destroyed, only deferred — the full-detail view restores the path and the
    /// uuid the default row hid. The third acceptance gate.
    #[tokio::test]
    async fn the_expanded_view_still_shows_full_detail() {
        let ui = TuiUi::new(TestBackend::new(120, 30));
        let uuid = "0a0fdec4-1111-2222-3333-444455556666";
        let full = format!("monitor 1: log at /var/log/jack/monitor-1.log id {uuid}");
        ui.emit(UiEvent::Notice {
            level: crate::NoticeLevel::Info,
            message: full.clone(),
        })
        .await;
        assert!(
            !frame(&ui).contains("/var/log/jack"),
            "the prompt screen redacts..."
        );
        ui.toggle_transcript_screen();
        let expanded = frame(&ui);
        assert!(
            expanded.contains("/var/log/jack/monitor-1.log"),
            "the full-detail view must restore the path; frame=\n{expanded}"
        );
        assert!(
            expanded.contains(uuid),
            "the full-detail view must restore the raw id; frame=\n{expanded}"
        );
    }

    /// #685: a retry ladder is ONE updating row, never one row per attempt.
    #[tokio::test]
    async fn retries_update_one_row_instead_of_appending() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        for attempt in 1..=4 {
            ui.emit(UiEvent::Notice {
                level: crate::NoticeLevel::Warn,
                message: format!("model call failed (reset); retrying — attempt {attempt} of 10"),
            })
            .await;
        }
        assert_eq!(
            ui.transcript.lock().unwrap().len(),
            1,
            "every attempt rewrites the same status row"
        );
        let text = frame(&ui);
        assert!(
            text.contains("attempt 4 of 10"),
            "the row shows the CURRENT attempt; frame=\n{text}"
        );
    }

    /// #685 (timing): a report that lands MID-TURN is on screen **before** the turn's final
    /// message — the operator's "I get it at the end post factum" — and the row is cleared when
    /// the turn ends so the transcript owns the report afterwards.
    #[tokio::test]
    async fn a_mid_turn_notice_is_visible_before_the_turn_finishes() {
        let ui = TuiUi::new(TestBackend::new(120, 20));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "working on it".into(),
        })
        .await;

        // The turn is STILL RUNNING — nothing has finished — and the report is already on screen.
        ui.set_live_notice(Some(
            "[background subagent sub-1 (\"explore\") update] probing",
        ));
        let text = frame(&ui);
        assert!(
            text.contains("sub-1"),
            "a notice that landed mid-turn must be visible before the turn ends:\n{text}"
        );
        assert!(
            text.contains("working on it"),
            "and the turn's own text is untouched beside it:\n{text}"
        );

        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::TurnFinished {
            turn: 1,
            stop_reason: crate::StopReason::EndTurn,
            detail: None,
        })
        .await;
        let text = frame(&ui);
        assert!(
            !text.contains("sub-1"),
            "the live row is cleared at the turn boundary; the transcript owns the report now:\n{text}"
        );
    }

    /// #319: a long single-line result never enters the chat pane. The transcript keeps the badge,
    /// and the blob is whole in the expand pager (no fold is needed once output has its own layer).
    #[tokio::test]
    async fn a_long_result_lives_in_the_pager_not_the_chat() {
        let ui = TuiUi::new(TestBackend::new(120, 20));
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "j1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "cat out.json"}),
        })
        .await;
        let blob = format!("{{\"rows\":\"{}\"}}", "y".repeat(400));
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "j1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: blob.clone(),
                data: None,
            },
        })
        .await;
        let chat = frame(&ui);
        assert!(
            !chat.contains("{\"rows\""),
            "the blob must not be drawn in the chat pane: {chat:?}"
        );
        assert!(
            chat.contains("$ cat out.json") && chat.contains("1 lines"),
            "the badge stands in for the output: {chat:?}"
        );
        // The full line is one keypress away, at its own layer.
        ui.toggle_card_pager();
        let pager = frame(&ui);
        assert!(
            pager.contains("{\"rows\""),
            "the pager carries the full result: {pager:?}"
        );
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
        assert!(
            text.contains("1 lines"),
            "the finished Edit call folds to its badge: \n{text}"
        );
        // #319 witness: the structured diff is the pager's body, where the output now lives.
        ui.toggle_card_pager();
        let pager = frame(&ui);
        assert!(pager.contains("-alpha"), "diff missing removal: \n{pager}");
        assert!(
            pager.contains("+overwrite"),
            "diff missing addition: \n{pager}"
        );
        assert!(
            !pager.contains("        The file"),
            "the plain summary should be replaced by the diff: \n{pager}"
        );
    }

    /// #295 U8 / #319: the answer hangs off Jack's `│ ` gutter as ONE block, while tool activity
    /// keeps the column-0 left edge (`● Name(args)` / `  ⎿  …`) — the two are not the same weight.
    /// #319 supersedes U8's eight-space gutter with the accent bar; the separation property this
    /// test names (answer block vs column-0 tool row) is unchanged.
    #[tokio::test]
    async fn the_answer_hangs_off_its_gutter_while_tool_rows_start_at_column_zero() {
        let ui = TuiUi::new(TestBackend::new(100, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "ANSWER_FIRST_AAA\nANSWER_SECOND_BBB\n\nANSWER_THIRD_CCC\n".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 2,
            call_id: "u8".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "echo U8_TOOL"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "u8".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "U8_RESULT".into(),
                data: None,
            },
        })
        .await;
        let rows: Vec<String> = frame(&ui).lines().map(str::to_string).collect();
        let drawn = rows.join("\n");
        let first = rows
            .iter()
            .position(|l| l.contains("ANSWER_FIRST_AAA"))
            .unwrap_or_else(|| panic!("first answer row missing: \n{drawn}"));
        let second = rows
            .iter()
            .position(|l| l.contains("ANSWER_SECOND_BBB"))
            .unwrap_or_else(|| panic!("second answer row missing: \n{drawn}"));
        assert!(
            rows[first].starts_with(JACK_GUTTER),
            "the first answer row keeps the gutter: \n{drawn}"
        );
        assert!(
            rows[second].starts_with(JACK_GUTTER),
            "every following answer row hangs off the gutter: \n{drawn}"
        );
        assert!(
            rows.iter().any(|l| l.starts_with(JACK_LABEL)),
            "the answer is headed by the `[jack]` speaker row: \n{drawn}"
        );
        // Contrast: the tool's badge is the column-0 form the answer must NOT share (#319).
        let tool = rows
            .iter()
            .position(|l| l.contains("echo U8_TOOL"))
            .unwrap_or_else(|| panic!("tool badge missing: \n{drawn}"));
        assert!(
            rows[tool].starts_with("$ "),
            "tool activity stays flush at column 0: \n{drawn}"
        );
        // Negative arm: the two shapes must not be interchangeable. A render that indents BOTH
        // the answer and the tool row to the gutter would satisfy the presence asserts above
        // while destroying the separation this test exists to measure — red it in both
        // directions: the tool row is not gutter-indented, and the answer row is not a
        // column-0 tool bullet.
        assert!(
            !rows[tool].starts_with(JACK_GUTTER),
            "the tool row must not adopt the answer gutter: \n{drawn}"
        );
        assert!(
            !rows[first].starts_with("$ "),
            "the answer must not adopt the tool badge shape: \n{drawn}"
        );
        // A blank separator between paragraphs stays EMPTY: an eight-space span would be copied
        // by a drag-select as content.
        let transcript = ui.transcript.lock().unwrap();
        assert!(
            !transcript.iter().any(|l| {
                !l.spans.is_empty() && l.spans.iter().all(|s| s.content.trim().is_empty())
            }),
            "a blank answer line must be empty, not whitespace-only: {:#?}",
            transcript
                .iter()
                .map(|l| l
                    .spans
                    .iter()
                    .map(|s| s.content.to_string())
                    .collect::<Vec<_>>())
                .collect::<Vec<_>>()
        );
    }

    /// A reply row past the fold budget is folded under its own gutter, and keeps its ink
    /// (#295/U8).
    ///
    /// The defect this pins: `render_assistant` handed each markdown row to the transcript
    /// unshaped, so a row too wide for the pane was wrapped by the paragraph widget to column 0
    /// and its continuation read as another actor's row — exactly the shape U6 removed from a long
    /// tool result. Three arms, because the obvious fold gets two of them wrong: the continuation
    /// carries the gutter, the row is **not** cut short (the model's words are the thing being
    /// read, so it folds rather than truncating), and a bold run that the fold splits keeps its
    /// styling on the continuation instead of being recoloured by a string-flattening fold.
    #[tokio::test]
    async fn a_long_answer_row_folds_under_its_gutter_and_keeps_its_ink() {
        let ui = TuiUi::new(TestBackend::new(120, 30));
        // Past the fold budget, with the bold run deliberately landing on a CONTINUATION row so
        // the ink arm measures the fold itself rather than only the row the gutter already fits.
        let text = format!(
            "{}**ANSWER_BOLD**{}`ANSWER_CODE`{}\n",
            "A".repeat(100),
            "B".repeat(100),
            "C".repeat(60)
        );
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta { turn: 1, text }).await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let rows: Vec<String> = frame(&ui).lines().map(str::to_string).collect();
        let drawn = rows.join("\n");
        {
            let transcript = ui.transcript.lock().unwrap();
            // Select the answer rows by their own gutter rather than by index: anything the
            // renderer draws above the reply (a greeting, a rule) would shift a positional slice
            // and quietly turn this test into a check of the wrong rows.
            let body: Vec<Vec<String>> = transcript
                .iter()
                .filter(|l| l.spans.first().is_some_and(|s| s.content == JACK_GUTTER))
                .map(|l| l.spans.iter().map(|s| s.content.to_string()).collect())
                .collect();
            assert!(
                body.len() >= 2,
                "a row past the fold budget must occupy several transcript rows: {body:?}"
            );
            for (i, line) in body.iter().enumerate() {
                assert_eq!(
                    line.first().map(String::as_str),
                    Some(JACK_GUTTER),
                    "answer row {i} must open with the gutter, never at column 0: {line:?}"
                );
            }
        }
        // The fold keeps the whole reply: no `… +N chars` tail, and the tokens survive intact.
        assert!(
            !drawn.contains("\u{2026} +"),
            "an answer row folds rather than truncating: \n{drawn}"
        );
        assert!(
            drawn.contains("ANSWER_BOLD") && drawn.contains("ANSWER_CODE"),
            "every styled run survives the fold: \n{drawn}"
        );
        // The bold run sits on a continuation row, not the first body row.
        let first_body = rows
            .iter()
            .find(|r| r.starts_with(JACK_GUTTER))
            .unwrap_or_else(|| panic!("no gutter-prefixed answer row: \n{drawn}"))
            .clone();
        assert!(
            !first_body.contains("ANSWER_BOLD"),
            "the fixture must place the bold run on a continuation row: \n{drawn}"
        );
        // Ink: the continuation that carries the bold run still paints it bold. Read back out of
        // the painted buffer, so a fold that flattens spans to plain text cannot pass by content.
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let text = buffer_text(buf);
        let row = text
            .lines()
            .position(|r| r.contains("ANSWER_BOLD"))
            .unwrap_or_else(|| panic!("the bold run is not drawn: \n{text}"));
        let bold =
            (0..buf.area.width).any(|x| buf[(x, row as u16)].modifier.contains(Modifier::BOLD));
        assert!(bold, "a folded continuation keeps its bold run: \n{text}");
    }

    /// The ink `(fg, modifier)` of the first non-blank cell of the row containing `needle`
    /// (#295/U8), read back out of the painted buffer — so a render that changes what a row
    /// *says* without changing how it is *drawn* is still caught.
    fn row_ink(ui: &TuiUi<TestBackend>, needle: &str) -> (Color, Modifier) {
        ui.draw();
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let text = buffer_text(buf);
        let row = text
            .lines()
            .position(|r| r.contains(needle))
            .unwrap_or_else(|| panic!("`{needle}` is not drawn"));
        for x in 0..buf.area.width {
            let cell = &buf[(x, row as u16)];
            if !cell.symbol().trim().is_empty() {
                return (cell.fg, cell.modifier);
            }
        }
        panic!("`{needle}` is drawn but its row has no ink");
    }

    /// #295 U8: the answer is drawn at a **different weight** from tool activity, not merely in a
    /// different place.
    ///
    /// The shape pin beside this one proves the gutter/column-0 separation. That is satisfiable
    /// while both layers are painted the same ink — which is precisely the issue's complaint that
    /// the answer is "otherwise same weight as everything else". Placement is not weight, so this
    /// reads the two layers' cells out of the frame and compares how they are painted.
    #[tokio::test]
    async fn the_answer_is_drawn_at_a_heavier_weight_than_tool_activity() {
        let ui = TuiUi::new(TestBackend::new(100, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "ANSWER_BODY_ZZZ\n".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 2,
            call_id: "u8w".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "echo WEIGHT_TOOL"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "u8w".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "WEIGHT_RESULT".into(),
                data: None,
            },
        })
        .await;

        // The speaker label IS the answer's weight: bold, in Jack's one accent.
        let (label_fg, label_mod) = row_ink(&ui, JACK_LABEL);
        assert!(
            label_mod.contains(Modifier::BOLD),
            "the answer's speaker label must be bold, got {label_mod:?}"
        );
        assert_eq!(
            label_fg,
            Theme::dark().resolve(Token::SpeakerJack),
            "the answer's speaker label carries Jack's accent"
        );

        // Tool activity stays in the neutral, non-bold ink — the weight the answer must NOT share.
        let (tool_fg, tool_mod) = row_ink(&ui, "echo WEIGHT_TOOL");
        assert!(
            !tool_mod.contains(Modifier::BOLD),
            "tool activity must not adopt the answer's bold weight, got {tool_mod:?}"
        );
        // Negative arm: the two layers must not collapse to one ink. A render that accented the
        // tool row too would satisfy the presence asserts above while undoing U8 entirely.
        assert_ne!(
            tool_fg, label_fg,
            "the answer and tool activity must not be painted the same colour"
        );
    }

    fn write_req() -> PermissionRequest {
        PermissionRequest {
            call_id: "c1".into(),
            tool: "Write".into(),
            input: serde_json::json!({
                "file_path": "/tmp/jack-perm-probe.txt", "content": "hello"
            }),
            reason: "not auto-approved".into(),
        }
    }

    /// The overlay renders the §5-pinned dialog strings (graded against interactive.md §5).
    #[tokio::test]
    async fn permission_dialog_overlay_renders_the_pinned_write_dialog() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_permission(&write_req());
        let text = frame(&ui);
        assert!(
            text.contains("● Write(jack-perm-probe.txt)"),
            "frame=\n{text}"
        );
        assert!(text.contains("Create file"), "frame=\n{text}");
        assert!(
            text.contains("Do you want to create jack-perm-probe.txt?"),
            "frame=\n{text}"
        );
        assert!(text.contains("❯ 1. Yes"), "frame=\n{text}");
        assert!(
            text.contains("2. Yes, allow all edits during this session (shift+tab)"),
            "frame=\n{text}"
        );
        assert!(text.contains("3. No"), "frame=\n{text}");
        assert!(
            text.contains("Esc to cancel · Tab to amend"),
            "frame=\n{text}"
        );
    }

    /// #899: `FreeText` is a DECISION, so the key reader's answer survives the dialog. Before the
    /// fix `apply_question_key` treated it like `Continue` and returned `None` — the typed answer
    /// was dropped on the floor with the dialog left open, which is the stall the issue reports.
    ///
    /// The `None`s on the way in are the point: opening the field, typing and the first empty
    /// `Enter` are all redraws, and only the submitted text decides anything.
    #[tokio::test]
    async fn a_submitted_free_text_answer_is_a_decision_and_clears_the_dialog() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_question(vec![crate::DialogQuestion {
            question: "Which colour?".into(),
            header: "Colour".into(),
            options: vec![
                crate::DialogChoice {
                    label: "Red".into(),
                    description: "A warm accent".into(),
                    preview: None,
                },
                crate::DialogChoice {
                    label: "Blue".into(),
                    description: "A cool accent".into(),
                    preview: None,
                },
            ],
            multi_select: false,
        }]);
        // Onto `Type something.` (two rows below the first option) and open the field.
        assert_eq!(ui.apply_question_key(QuestionKey::Down), None);
        assert_eq!(ui.apply_question_key(QuestionKey::Down), None);
        assert_eq!(ui.apply_question_key(QuestionKey::Select), None);
        assert!(ui.question_is_typing(), "the field never opened (#899)");

        // An EMPTY Enter is a redraw, never a decision — this is the #899 stall, asserted first so
        // the field is still empty when it runs.
        assert_eq!(
            ui.apply_question_key(QuestionKey::Select),
            None,
            "empty Enter"
        );
        assert!(
            ui.question_is_typing(),
            "an empty Enter closed the field (#899)"
        );

        // Typing is a redraw too.
        for c in "Mauve".chars() {
            ui.question_type(c);
        }

        // The submitted text IS the decision, and it carries exactly what was typed.
        assert_eq!(
            ui.apply_question_key(QuestionKey::Select),
            Some(QuestionOutcome::FreeText {
                index: 0,
                text: "Mauve".into()
            })
        );
        // …and the dialog is gone, so nothing is left holding the keys.
        assert!(
            !ui.modal_is_question(),
            "the dialog stayed open after the answer (#899)"
        );
    }

    /// T-39 (#288): an oversized body must not push the question, the options or the footer off the
    /// frame. At a deliberately small height the *body* is what truncates, announced with the same
    /// `… N more lines` marker the plan-exit preview uses — the human must never be asked to choose
    /// between options they cannot see.
    #[tokio::test]
    async fn permission_dialog_keeps_its_question_options_and_footer_when_the_body_overflows() {
        let ui = TuiUi::new(TestBackend::new(90, 14));
        let content: String = (1..=40).map(|i| format!("body line {i}\n")).collect();
        let oversized = PermissionRequest {
            call_id: "c-overflow".into(),
            tool: "Write".into(),
            input: serde_json::json!({
                "file_path": "/tmp/jack-perm-overflow.txt",
                "content": content,
            }),
            reason: "not auto-approved".into(),
        };
        ui.render_permission(&oversized);
        let text = frame(&ui);
        assert!(
            text.contains("Do you want to create jack-perm-overflow.txt?"),
            "the question must stay on screen:\n{text}"
        );
        assert!(text.contains("❯ 1. Yes"), "option 1:\n{text}");
        assert!(
            text.contains("2. Yes, allow all edits during this session (shift+tab)"),
            "option 2:\n{text}"
        );
        assert!(text.contains("3. No"), "option 3:\n{text}");
        assert!(
            text.contains("Esc to cancel · Tab to amend"),
            "the footer must stay on screen:\n{text}"
        );
        assert!(
            text.contains("more lines"),
            "the truncated body must be announced by the shared marker:\n{text}"
        );
    }

    /// `request_permission` returns the queued answer, and clears the overlay afterward.
    #[tokio::test]
    async fn request_permission_returns_the_queued_answer_and_clears_the_dialog() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.queue_permission_decision(PermissionDecision::AllowAlways);
        let decision = ui.request_permission(write_req()).await;
        assert_eq!(decision, PermissionDecision::AllowAlways);
        let text = frame(&ui);
        assert!(
            !text.contains("Do you want to create"),
            "dialog should be cleared: \n{text}"
        );
    }

    /// With no queued answer (no key capture yet), the dialog fails closed.
    #[tokio::test]
    async fn request_permission_without_an_answer_denies() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        let decision = ui.request_permission(write_req()).await;
        assert!(!decision.permits());
    }

    /// #77: shift+tab moves the cursor to the allow-always option; a following Enter confirms it.
    #[tokio::test]
    async fn dialog_keys_select_then_confirm_allow_always() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_permission(&write_req());
        assert_eq!(ui.apply_dialog_key(crate::Key::SHIFT_TAB), None); // moves cursor only
        assert_eq!(
            ui.apply_dialog_key(crate::Key::ENTER),
            Some(PermissionDecision::AllowAlways)
        );
    }

    /// #77: Esc cancels the dialog (deny).
    #[tokio::test]
    async fn dialog_escape_cancels() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_permission(&write_req());
        assert_eq!(
            ui.apply_dialog_key(crate::Key::ESC),
            Some(PermissionDecision::Deny { feedback: None })
        );
    }

    /// T-38: while a dialog is open, `Ctrl-C` answers **no** (the same deny as Esc) rather than
    /// killing the app — so it must resolve through the dialog keymap, not fall through.
    #[tokio::test]
    async fn dialog_ctrl_c_answers_no() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_permission(&write_req());
        assert_eq!(
            ui.apply_dialog_key(crate::Key::CTRL_C),
            Some(PermissionDecision::Deny { feedback: None })
        );
    }

    /// A checkpoint with a turn, a label, and any untracked paths (#232).
    fn ckpt(turn: u64, label: &str, untracked: &[&str]) -> Checkpoint {
        Checkpoint {
            turn_index: turn,
            label: label.to_string(),
            files: vec![],
            untracked: untracked.iter().map(std::path::PathBuf::from).collect(),
        }
    }

    /// #232: the picker returns the queued choice, and clears the overlay afterward.
    #[tokio::test]
    async fn request_rewind_returns_the_queued_choice_and_clears_the_picker() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.queue_rewind_choice(RewindChoice::Restore {
            checkpoint: 1,
            scope: crate::RewindScope::Both,
        });
        let choice = ui
            .request_rewind(&[ckpt(1, "a", &[]), ckpt(2, "b", &[])])
            .await;
        assert_eq!(
            choice,
            RewindChoice::Restore {
                checkpoint: 1,
                scope: crate::RewindScope::Both
            }
        );
        let text = frame(&ui);
        assert!(
            !text.contains("Rewind to a checkpoint"),
            "picker should be cleared: \n{text}"
        );
    }

    /// #232: with no queued answer (no key capture yet), the picker cancels — restores nothing.
    #[tokio::test]
    async fn request_rewind_without_an_answer_cancels() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        let choice = ui.request_rewind(&[ckpt(1, "a", &[])]).await;
        assert_eq!(choice, RewindChoice::Cancel);
    }

    /// #232 acceptance: the untracked note is ON SCREEN whenever the picker is open, and the
    /// flagged paths are reported — a rewind must never silently discard them.
    #[tokio::test]
    async fn rewind_picker_draws_the_untracked_note_and_paths() {
        let ui = TuiUi::new(TestBackend::new(120, 30));
        ui.render_rewind(&[ckpt(1, "a", &["/w/shell.txt"])]);
        let text = frame(&ui);
        assert!(
            text.contains("untracked"),
            "the untracked note must be on screen:\n{text}"
        );
        assert!(
            text.contains("/w/shell.txt"),
            "the flagged path must be reported:\n{text}"
        );
        assert!(
            text.contains("1. turn 1"),
            "checkpoint rows are drawn:\n{text}"
        );
    }

    /// #232: the untracked note stays on screen even with no checkpoints yet.
    #[tokio::test]
    async fn rewind_picker_shows_the_untracked_note_with_no_checkpoints() {
        let ui = TuiUi::new(TestBackend::new(120, 30));
        ui.render_rewind(&[]);
        let text = frame(&ui);
        assert!(text.contains("untracked"), "\n{text}");
    }

    /// #232/#77: moving the cursor then Enter restores the highlighted checkpoint.
    #[tokio::test]
    async fn rewind_keys_select_then_confirm() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_rewind(&[ckpt(1, "a", &[]), ckpt(2, "b", &[])]);
        ui.rewind_move(1);
        assert_eq!(
            ui.apply_rewind_key(crate::Key::ENTER),
            Some(RewindChoice::Restore {
                checkpoint: 1,
                scope: crate::RewindScope::Both
            })
        );
    }

    /// #232/#77: Esc cancels the picker, restoring nothing.
    #[tokio::test]
    async fn rewind_escape_cancels() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_rewind(&[ckpt(1, "a", &[])]);
        assert_eq!(
            ui.apply_rewind_key(crate::Key::ESC),
            Some(RewindChoice::Cancel)
        );
    }

    /// T-41: the opt-in overlay renders Jack's own question and the two options.
    #[tokio::test]
    async fn mode_confirm_overlay_renders_the_optin() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_mode_confirm();
        assert!(ui.modal_is_mode_confirm());
        let text = frame(&ui);
        assert!(
            text.contains("Enable bypass permissions"),
            "the opt-in prompt did not render (T-41):\n{text}"
        );
        assert!(
            text.contains("run everything without asking"),
            "option 1 did not render (T-41):\n{text}"
        );
    }

    /// T-41: Enter on the default selection (option 1) accepts the opt-in and clears the dialog.
    #[tokio::test]
    async fn mode_confirm_enter_accepts_then_closes() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_mode_confirm();
        ui.mode_confirm_move(1); // → option 2
        ui.mode_confirm_move(-1); // → back to option 1
        assert_eq!(ui.mode_confirm_selected(), 1);
        assert_eq!(ui.apply_mode_confirm_key(crate::Key::ENTER), Some(true));
        assert!(
            !ui.modal_is_mode_confirm(),
            "the dialog stayed open after Enter (T-41)"
        );
    }

    /// T-41: choosing option 2 (keep asking) declines.
    #[tokio::test]
    async fn mode_confirm_second_option_declines() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_mode_confirm();
        ui.mode_confirm_move(1);
        assert_eq!(ui.mode_confirm_selected(), 2);
        assert_eq!(ui.apply_mode_confirm_key(crate::Key::ENTER), Some(false));
    }

    /// T-41: Esc and Ctrl-C both answer **no** (the T-38 rule for an open dialog), and only
    /// confirm/cancel are terminal — `shift+tab`/`tab` are swallowed.
    #[tokio::test]
    async fn mode_confirm_escape_and_ctrl_c_decline_and_other_keys_do_not() {
        let ui = TuiUi::new(TestBackend::new(90, 24));
        ui.render_mode_confirm();
        assert_eq!(ui.apply_mode_confirm_key(crate::Key::SHIFT_TAB), None);
        assert!(ui.modal_is_mode_confirm());
        assert_eq!(ui.apply_mode_confirm_key(crate::Key::ESC), Some(false));
        assert!(!ui.modal_is_mode_confirm());

        ui.render_mode_confirm();
        assert_eq!(ui.apply_mode_confirm_key(crate::Key::CTRL_C), Some(false));
        assert!(!ui.modal_is_mode_confirm());

        // No dialog open ⇒ no answer.
        assert_eq!(ui.apply_mode_confirm_key(crate::Key::ENTER), None);
    }

    /// #77: queued input is drained in order by `next_input`; an empty queue quits.
    #[tokio::test]
    async fn queued_input_is_consumed_then_quits() {
        let ui = TuiUi::new(TestBackend::new(40, 8));
        ui.queue_input(InputEvent::Submit {
            text: "hi".into(),
            display: String::new(),
            images: Vec::new(),
        });
        assert_eq!(
            ui.next_input().await,
            InputEvent::Submit {
                text: "hi".into(),
                display: String::new(),
                images: Vec::new(),
            }
        );
        assert_eq!(ui.next_input().await, InputEvent::Quit);
    }

    // --- #186: a completed turn must render whole (text -> tool_use -> tool_result -> text) ------

    /// #186 signal (b): an assistant reply containing a paragraph break must render the break, not
    /// weld the paragraphs together. ratatui's `Line` **removes** `\n` (`Line::from("a\nb")` renders
    /// `"ab"`), so a whole reply pushed as one span renders `P1P2` with the break eaten — the
    /// on-screen `...parallel).I've got` the operator saw.
    #[tokio::test]
    async fn assistant_paragraph_break_survives_rendering() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "PARA_ONE_ZZZ\n\nPARA_TWO_QQQ".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let text = frame(&ui);
        assert!(
            text.contains("PARA_ONE_ZZZ"),
            "first paragraph missing:\n{text}"
        );
        assert!(
            text.contains("PARA_TWO_QQQ"),
            "second paragraph missing:\n{text}"
        );
        assert!(
            !text.contains("PARA_ONE_ZZZPARA_TWO_QQQ"),
            "the paragraph break was eaten — the paragraphs welded onto one row (#186):\n{text}"
        );
    }

    /// #186 signal (c): in a turn shaped text -> tool_use -> tool_result -> text, the answer that
    /// follows the tool call must open its OWN attributed `Jack:` line. Before the fix the resumed
    /// text was appended to the `[tool result]` row (no attribution) and read as tool output.
    #[tokio::test]
    async fn post_tool_answer_opens_its_own_attributed_line() {
        let ui = TuiUi::new(TestBackend::new(72, 16));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        // Assistant message 1: text followed by a `tool_use` in the SAME message.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "BEFORE_AAA\n\n".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "g1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "res_ccc_cmd"}),
        })
        .await;
        ui.emit(UiEvent::ToolCallStarted {
            call_id: "g1".into(),
        })
        .await;
        // The tool result (a user message on the wire).
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "g1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "RES_CCC".into(),
                data: None,
            },
        })
        .await;
        // Assistant message 2: the final answer.
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "AFTER_BBB".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let text = frame(&ui);
        assert!(
            text.contains("$ res_ccc_cmd"),
            "the tool call badge is missing:\n{text}"
        );
        assert!(
            text.contains("\u{2714} ok"),
            "the tool result badge is missing:\n{text}"
        );
        assert!(
            text.lines().any(|l| l.contains("\u{2502} AFTER_BBB")),
            "the post-tool answer was not rendered with its own attribution (#186):\n{text}"
        );
    }

    /// #186 signals (a)/(c): a turn taller than the pane must not silently drop its tail. The pane
    /// is a fixed height and never had a scroll offset, so it rendered from the TOP and clipped
    /// everything below the fold — a completed turn that looked like it died mid-sentence. The view
    /// must anchor to the newest content, so the end of the turn is always on screen.
    #[tokio::test]
    async fn an_over_tall_transcript_scrolls_to_its_tail() {
        let ui = TuiUi::new(TestBackend::new(50, 12));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        let body: String = (0..30).map(|n| format!("MARK_{n:02}\n")).collect();
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: body,
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let text = frame(&ui);
        assert!(
            text.contains("MARK_29"),
            "the tail of the turn is off-screen (#186):\n{text}"
        );
        assert!(
            !text.contains("MARK_00"),
            "the view did not scroll — it is still top-anchored (#186):\n{text}"
        );
    }

    // --- T-20/T-22: the transcript is rendered through a viewport window ------------------------

    /// With no scroll-back the window is exactly the tail: the last `view` rows.
    #[test]
    fn viewport_window_defaults_to_the_tail() {
        let heights = [1u16; 30];
        assert_eq!(viewport_window(&heights, 10, 0), (20, 30, 0));
    }

    /// A scroll-back of `back` rows slides the window up by that many rows.
    #[test]
    fn viewport_window_honours_the_scroll_back() {
        let heights = [1u16; 30];
        // total 30, tail = 20, offset = 20 - 5 = 15; 10 rows shown → lines 15..25.
        assert_eq!(viewport_window(&heights, 10, 5), (15, 25, 0));
    }

    /// The slice handed to the paragraph is bounded by the viewport, not the history (T-20): a
    /// ten-thousand-line transcript still yields a `view`-sized window.
    #[test]
    fn viewport_window_is_bounded_by_the_viewport_not_the_history() {
        let heights = [1u16; 10_000];
        let (start, end, scroll) = viewport_window(&heights, 20, 0);
        assert_eq!(scroll, 0);
        assert_eq!(end - start, 20, "the window must not grow with the history");
        assert_eq!(start, 9_980);
    }

    /// A multi-row (word-wrapped) line is not cut in the middle of the window: the slice begins at
    /// the line **containing** the target row, and the row offset inside it becomes the scroll.
    #[test]
    fn viewport_window_accounts_for_multi_row_lines() {
        // rows: line0 = 0..5, line1 = 5..10. view 3 of 10 rows → offset 7, inside line1.
        assert_eq!(viewport_window(&[5, 5], 3, 0), (1, 2, 2));
        // A view landing exactly on a line boundary starts at that line with no inner scroll.
        assert_eq!(viewport_window(&[3, 3, 3], 3, 0), (2, 3, 0));
    }

    /// Degenerate inputs are empty windows, never a panic.
    #[test]
    fn viewport_window_handles_empty_inputs() {
        assert_eq!(viewport_window(&[], 10, 0), (0, 0, 0));
        assert_eq!(viewport_window(&[1, 1, 1], 0, 0), (0, 0, 0));
    }

    /// An empty transcript line still occupies a row; a long line wraps to more at a narrow width.
    #[test]
    fn wrapped_height_counts_rows_at_the_pane_width() {
        assert_eq!(wrapped_height(&Line::from(""), 40), 1);
        assert_eq!(wrapped_height(&Line::from("short"), 40), 1);
        assert!(
            wrapped_height(&Line::from("x".repeat(200)), 40) > 1,
            "a 200-column line must wrap to more than one row at width 40"
        );
    }

    // --- #189: a tool result renders WHOLE, not just its first line -----------------------------

    /// #189: a tool result is rendered in full — every line, newlines preserved — not collapsed to
    /// its first line, and the `Read` line-number gutter is stripped so the visible text is the
    /// file's content rather than `     1\t…`.
    #[tokio::test]
    async fn a_tool_result_renders_every_line_and_strips_the_read_gutter() {
        let ui = TuiUi::new(TestBackend::new(80, 16));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "r1".into(),
            name: "Read".into(),
            input: serde_json::json!({}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "r1".into(),
            outcome: crate::ToolOutcome::Ok {
                // A Read-style body: a line-number gutter on every line; the buggy renderer showed
                // only the first of these.
                content: "     1\tfrom calc import add, subtract, multiply\n     2\t# TODO: fix me\n     3\tmultiply(2, 3)".into(),
                data: None,
            },
        })
        .await;
        let text = frame(&ui);
        // #319 witness: the finished call folds to its one-line badge in the transcript; the
        // every-line guarantee (#189) moved with the body into the expand pager.
        assert!(
            text.contains("\u{00bb} read") && text.contains("3 lines"),
            "the finished call folds to its badge row: \n{text}"
        );
        assert!(
            !text.contains("from calc import add"),
            "the body must not ride the chat transcript (#319): \n{text}"
        );
        ui.toggle_card_pager();
        let pager = frame(&ui);
        assert!(
            pager.contains("from calc import add"),
            "the first line is missing from the expand pager:\n{pager}"
        );
        assert!(
            pager.contains("multiply(2, 3)") && pager.contains("TODO"),
            "the tool result was truncated to its first line (#189):\n{pager}"
        );
        assert!(
            !pager.contains('\t') && !pager.contains("     1"),
            "the Read line-number gutter was not stripped (#189):\n{pager}"
        );
    }

    /// #202: `ask_workspace_trust` returns the chosen index, and **fail-closed** `None` when no
    /// answer is obtained — `None` must never be read as trust.
    #[test]
    fn ask_workspace_trust_returns_the_answer_or_none_fail_closed() {
        let ui = TuiUi::new(TestBackend::new(80, 20));
        // No queued answer ⇒ None (fail closed).
        assert_eq!(ui.ask_workspace_trust(std::path::Path::new("/tmp/x")), None);
        // A queued index comes back verbatim (0 = the "Yes, I trust" option).
        ui.queue_trust_answer(0);
        assert_eq!(
            ui.ask_workspace_trust(std::path::Path::new("/tmp/x")),
            Some(0)
        );
    }

    /// #199: the Read gutter is stripped **only for `Read`** — a `Bash` result shaped `  <n>\t…`
    /// must keep its first column.
    #[tokio::test]
    async fn the_read_gutter_is_stripped_only_for_read() {
        let ui = TuiUi::new(TestBackend::new(90, 10));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "b1".into(),
            name: "Bash".into(),
            input: serde_json::json!({}),
        })
        .await;
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "b1".into(),
            outcome: crate::ToolOutcome::Ok {
                content: "     7\tKEEPGUTTER_ZZZ".into(),
                data: None,
            },
        })
        .await;
        let text = frame(&ui);
        // #319 witness: the body lives in the expand pager; the gutter rule (#199) is asserted
        // there, where the output is now drawn.
        assert!(
            text.contains("1 lines"),
            "the finished Bash call folds to its badge: \n{text}"
        );
        ui.toggle_card_pager();
        let pager = frame(&ui);
        assert!(
            pager.contains("     7"),
            "a Bash line shaped `  <n>\\t…` lost its first column — the Read gutter must be Read-only (#199):\n{pager}"
        );
    }

    /// #199/#319: unbounded output cannot swamp the pane — the folded badge names the whole count
    /// (`30 lines`) and the expand pager carries every line, uncapped because it scrolls. The
    /// transcript no longer caps with a `+N lines` remainder: it draws no body at all (#319).
    #[tokio::test]
    async fn a_folded_result_names_its_count_and_expands_uncapped() {
        let ui = TuiUi::new(TestBackend::new(90, 20));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "r2".into(),
            name: "Read".into(),
            input: serde_json::json!({}),
        })
        .await;
        let body: String = (0..30).map(|n| format!("LINE_{n:02}\n")).collect();
        ui.emit(UiEvent::ToolCallFinished {
            call_id: "r2".into(),
            outcome: crate::ToolOutcome::Ok {
                content: body,
                data: None,
            },
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("30 lines"),
            "the badge names the whole output (#199/#319):\n{text}"
        );
        assert!(
            !text.contains("LINE_17"),
            "the 30-line body stays out of the chat pane (#319):\n{text}"
        );
        ui.toggle_card_pager();
        let top = frame(&ui);
        assert!(
            top.contains("LINE_00"),
            "the pager opens at the top of the output: \n{top}"
        );
        ui.scroll(ScrollCmd::End);
        let tail = frame(&ui);
        assert!(
            tail.contains("LINE_29"),
            "every line is reachable, uncapped — `End` lands on the last one: \n{tail}"
        );
    }

    // --- T-11: a multiline composer ----------------------------------------------------------

    /// T-11: a composer holding a `\n` renders each physical line, the first carrying the `❯ `
    /// prompt and the rest a two-cell continuation indent.
    #[tokio::test]
    async fn a_multiline_composer_renders_each_line() {
        let ui = TuiUi::new(TestBackend::new(40, 10));
        ui.set_composer("first\nsecond");
        let text = frame(&ui);
        assert!(text.contains("first"), "line 1 missing:\n{text}");
        assert!(text.contains("second"), "line 2 missing:\n{text}");
        assert!(
            text.lines().any(|l| l.contains("  second")),
            "the second line needs the continuation indent (T-11):\n{text}"
        );
    }

    /// #836: a long line WRAPS instead of running off the right edge. Before this the composer
    /// drew the whole text into one `Line`, so everything past the frame width was simply not on
    /// screen — the operator could not see what they were typing.
    #[tokio::test]
    async fn a_long_composer_line_wraps_inside_the_box() {
        for width in [80u16, 160] {
            let ui = TuiUi::new(TestBackend::new(width, 20));
            let long = format!("HEAD{}", "x".repeat(300));
            ui.set_composer(&long);
            let text = frame(&ui);
            // Both ends of the draft are on screen; the tail is what used to be clipped away.
            assert!(
                text.contains("HEADxxx"),
                "the head is missing at {width}:\n{text}"
            );
            assert!(
                text.contains(&"x".repeat(60)),
                "no run of the draft survived whole at {width}:\n{text}"
            );
            // No rendered row may exceed the frame, or it is still being clipped.
            for row in text.lines() {
                assert!(
                    row.chars().count() <= width as usize,
                    "row wider than the {width}-col frame: {row:?}"
                );
            }
        }
    }

    /// #836: a MULTI-LINE command keeps its line breaks — the regression that made a three-line
    /// command read as a different command. Each line lands on its own row, and a line too long
    /// for the frame wraps within it.
    #[tokio::test]
    async fn a_multiline_command_keeps_its_breaks_and_wraps() {
        for width in [80u16, 160] {
            let ui = TuiUi::new(TestBackend::new(width, 24));
            let cmd = "ssh -o BatchMode=yes host 'L1_ALPHA'\nL2_BRAVO\nL3_CHARLIE";
            ui.set_composer(cmd);
            let text = frame(&ui);
            for needle in ["L1_ALPHA", "L2_BRAVO", "L3_CHARLIE"] {
                assert!(
                    text.lines().any(|l| l.contains(needle)),
                    "{needle} is not on its own row at {width}:\n{text}"
                );
            }
            for row in text.lines() {
                assert!(
                    row.chars().count() <= width as usize,
                    "row wider than the {width}-col frame: {row:?}"
                );
            }
        }
    }

    /// #836: a draft taller than the cap scrolls the VIEW to the caret instead of growing the
    /// frame without bound — and the caret stays inside the box.
    #[tokio::test]
    async fn an_over_tall_draft_scrolls_and_keeps_the_caret_visible() {
        let ui = TuiUi::new(TestBackend::new(40, 24));
        let draft = (0..20)
            .map(|i| format!("R{i:02}"))
            .collect::<Vec<_>>()
            .join("\n");
        ui.set_composer(&draft);
        let text = frame(&ui);
        // The cap holds: the tallest rows are not all on screen...
        assert!(!text.contains("R00"), "the view did not scroll:\n{text}");
        // ...but the tail, where the caret is, is.
        assert!(text.contains("R19"), "the caret row is off screen:\n{text}");
        let (_, caret_y) = cursor_pos(&ui);
        assert!(
            caret_y < 24,
            "the caret was parked outside the frame at y={caret_y}"
        );
    }

    /// #836: every row `wrap_line` produces fits the budget — the whole point. A single
    /// 300-char WORD has no space to break at, so it must hard-break; a `used > start` slip
    /// (comparing a display width with a char index) would weld it back into one long row.
    #[test]
    fn every_wrapped_row_fits_the_budget() {
        for width in [20u16, 78, 158] {
            for text in [
                "x".repeat(300),
                "a ".repeat(150),
                "the quick brown fox ".repeat(20),
            ] {
                let rows = wrap_line(&text, width, None);
                assert!(rows.len() > 1, "no wrap at {width}: {rows:?}");
                for r in &rows {
                    let w = Span::raw(r.text.clone()).width();
                    assert!(w <= width as usize, "row {w} > {width}: {:?}", r.text);
                }
                // Nothing is lost: the words survive the fold in order.
                let joined: String = rows.iter().map(|r| r.text.clone()).collect();
                let squash = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
                assert_eq!(squash(&joined), squash(&text));
            }
        }
    }

    /// #836: the caret is carried onto the row it falls in — exactly one row carries it, and a
    /// caret AT a wrap point goes to the following row, where the next typed char will land.
    #[test]
    fn the_caret_follows_its_text_across_a_wrap() {
        let text = "ab cd ef gh ij kl mn op";
        let rows = wrap_line(text, 8, Some(6));
        let marked: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.caret_at.is_some())
            .map(|(i, _)| i)
            .collect();
        assert_eq!(
            marked.len(),
            1,
            "exactly one row carries the caret: {rows:?}"
        );
        // Offset 6 is the `e` of `ef`; whatever row holds it, the column must point at it.
        let (i, col) = rows
            .iter()
            .enumerate()
            .find_map(|(i, r)| r.caret_at.map(|c| (i, c as usize)))
            .unwrap();
        let rest: Vec<char> = rows[i].text.chars().collect();
        assert!(
            rest[col..].iter().collect::<String>().starts_with("ef"),
            "caret row {i} col {col} points at {:?}, not the expected `ef`",
            rows[i].text
        );
    }

    /// #836: the caret's column never reaches the row's end when a wrap point sits there, so the
    /// terminal cursor is never parked one cell past the box's inner edge.
    #[test]
    fn a_caret_on_a_wrap_point_moves_to_the_next_row() {
        let text = "abcdef ghij klmn";
        let rows = wrap_line(text, 6, Some(6));
        let (i, col) = rows
            .iter()
            .enumerate()
            .find_map(|(idx, r)| r.caret_at.map(|c| (idx, c as usize)))
            .unwrap();
        assert!(
            col < rows[i].text.chars().count(),
            "caret past the row: {rows:?}"
        );
        assert_eq!(
            i, 1,
            "the caret belongs on the row starting at the wrap, got {rows:?}"
        );
    }

    /// T-11: the caret's char index maps to its `(line, column)` across a multiline buffer.
    #[test]
    fn caret_line_col_maps_across_lines() {
        assert_eq!(caret_line_col("a\nbb\nc", 0), (0, 0));
        assert_eq!(caret_line_col("a\nbb\nc", 1), (0, 1));
        assert_eq!(caret_line_col("a\nbb\nc", 2), (1, 0));
        assert_eq!(caret_line_col("a\nbb\nc", 4), (1, 2));
        assert_eq!(caret_line_col("a\nbb\nc", 5), (2, 0));
        assert_eq!(caret_line_col("a\nbb\nc", 99), (2, 1));
    }

    /// T-11: a multiline user turn renders its two lines on separate rows (attributed first,
    /// indented second) rather than welding them into `line1line2`.
    #[tokio::test]
    async fn a_multiline_user_turn_renders_both_lines() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::UserTurn {
            turn: 1,
            text: "LINE_ONE_ZZZ\nLINE_TWO_QQQ".into(),
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.lines()
                .any(|l| l.contains("operator@jack \u{276f} LINE_ONE_ZZZ")),
            "the first line lost its attribution (T-11):\n{text}"
        );
        assert!(
            text.lines().any(|l| l.contains("LINE_TWO_QQQ")),
            "the second line is missing (T-11):\n{text}"
        );
        assert!(
            !text.contains("LINE_ONE_ZZZLINE_TWO_QQQ"),
            "the two lines welded onto one row (T-11):\n{text}"
        );
    }

    // --- #189: the remaining markdown constructs — fences, numbered lists, block quotes --------

    /// #189: a fenced code block renders its **body** (indented) and drops the ``` markers. Before
    /// the fence support the markers and the body were all emitted as plain prose.
    #[tokio::test]
    async fn a_fenced_code_block_renders_its_body_and_drops_the_markers() {
        let ui = TuiUi::new(TestBackend::new(60, 16));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "Intro:\n\n```rust\nCODE_ONE_ZZZ\nCODE_TWO_QQQ\n```\n\nDone.".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let text = frame(&ui);
        assert!(text.contains("CODE_ONE_ZZZ"), "code body missing:\n{text}");
        assert!(text.contains("CODE_TWO_QQQ"), "code body missing:\n{text}");
        assert!(
            !text.contains("```"),
            "the fence markers must not be drawn (#189):\n{text}"
        );
        assert!(
            text.lines().any(|l| l.contains("  CODE_ONE_ZZZ")),
            "the code body must be indented (#189):\n{text}"
        );
    }

    /// **T-30:** a fenced body's keyword and number are coloured from the **active theme** — the
    /// same source under two themes yields each theme's own colour, so re-hueing code is a theme
    /// edit and never a renderer change.
    #[test]
    fn a_fenced_code_body_is_highlighted_against_the_active_theme() {
        let text = "```rust\nlet x = 1; // c\n```";
        let dark = render_markdown(text, &Theme::dark());
        let body = dark.first().expect("a code body line");
        let kw = body
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "let")
            .expect("a `let` keyword span");
        assert_eq!(kw.style.fg, Some(Theme::dark().resolve(Token::CodeKeyword)));
        assert!(
            body.spans.iter().any(|s| s.content.as_ref() == "1"),
            "the numeric literal is present"
        );

        // A theme that re-hues the keyword token changes the span — no renderer edit.
        let custom = Theme::new(
            "t",
            &[(Token::CodeKeyword, crate::theme::Rgb::new(1, 2, 3))],
        );
        let alt = render_markdown(text, &custom);
        let kw2 = alt[0]
            .spans
            .iter()
            .find(|s| s.content.as_ref() == "let")
            .expect("a `let` keyword span");
        assert_eq!(kw2.style.fg, Some(custom.resolve(Token::CodeKeyword)));
        assert_ne!(kw.style.fg, kw2.style.fg, "the active theme drives the hue");
    }

    /// #189: an ordered-list item keeps its own number, distinct from a bullet.
    #[tokio::test]
    async fn a_numbered_list_renders_with_its_numbers() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "Steps:\n1. NUM_ONE_ZZZ\n2. NUM_TWO_QQQ".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let text = frame(&ui);
        assert!(text.contains("1. NUM_ONE_ZZZ"), "1st item missing:\n{text}");
        assert!(text.contains("2. NUM_TWO_QQQ"), "2nd item missing:\n{text}");
    }

    /// #189: a block quote renders with a per-row quote marker, not as bare prose.
    #[tokio::test]
    async fn a_block_quote_renders_with_a_marker() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "> QUOTE_ZZZ".into(),
        })
        .await;
        ui.emit(UiEvent::AssistantTextDone { turn: 1 }).await;
        let text = frame(&ui);
        assert!(text.contains("QUOTE_ZZZ"), "quote body missing:\n{text}");
        assert!(
            text.lines().any(|l| l.contains("\u{2502} QUOTE_ZZZ")),
            "a block quote must carry a quote marker (#189):\n{text}"
        );
    }

    /// #202 regression: the composer caret must follow the typed text. Before the fix it was
    /// written ONLY by the click handler, so it stayed 0 and the rendered cursor never left the
    /// prompt while the text grew past it.
    #[test]
    fn typing_advances_the_composer_cursor() {
        let ui = TuiUi::new(TestBackend::new(40, 8));
        ui.set_composer("abc");
        assert_eq!(
            ui.composer_cursor_col(),
            3,
            "the caret must follow the typed text (#202)"
        );
        ui.set_composer("ab");
        assert_eq!(
            ui.composer_cursor_col(),
            2,
            "backspace moves the caret back"
        );
        ui.set_composer("");
        assert_eq!(ui.composer_cursor_col(), 0);
    }

    /// #771: a SET status keeps a floor of cells even when the fields would eat the whole row.
    ///
    /// The defect: the fitter cut the finished row at the width, so a bar whose fields already
    /// reached the edge had nothing left for the notice — it was DROPPED, and the `…` was drawn on
    /// the last field (`[run: 1 ag…`). That reads as a cut field, not a cut status, and says nothing
    /// about why the turn ended. The fix sheds fields WHOLE to leave the status `STATUS_FLOOR` cells
    /// and puts the mark in the notice.
    ///
    /// The session label is the lever: it is a field, and a long one pushes the bar past the frame
    /// at this width, exactly as a long model id would.
    #[tokio::test]
    async fn a_set_status_survives_a_bar_whose_fields_fill_the_row() {
        let ui = TuiUi::new(TestBackend::new(52, 10));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        ui.set_session_label("a-session-label-long-enough-to-fill-the-barrow-771");
        ui.set_model("a-long-model-id/provider-name");
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallStarted {
            call_id: "t1".into(),
        })
        .await;
        ui.emit(UiEvent::TurnFinished {
            turn: 1,
            stop_reason: crate::StopReason::Error,
            detail: Some(
                "a budget this run needed was spent, so anything it did not check is unverified"
                    .into(),
            ),
        })
        .await;

        let text = frame(&ui);
        let bar = text
            .lines()
            .find(|line| line.contains("bob(+jack)"))
            .unwrap_or_else(|| panic!("the irc bar is not on screen:\n{text}"))
            .to_string();
        // The row still fits the frame.
        assert!(
            bar.trim_end().chars().count() <= 52,
            "the bar overflowed the frame:\n{bar:?}"
        );
        // The status is present and marks its own cut, rather than being dropped.
        assert!(
            bar.contains("a budget"),
            "a set status was dropped instead of cut (#771):\n{bar:?}"
        );
        assert!(
            bar.trim_end().ends_with('\u{2026}'),
            "the cut status must end in an `…` (#771):\n{bar:?}"
        );
        // Exactly one cell between the last field and the notice.
        assert!(
            !bar.contains("]  a budget"),
            "the notice was pushed two cells off the field:\n{bar:?}"
        );
        // The identity fields the rule protects are intact — no field was cut mid-way.
        assert!(
            bar.starts_with('[') && bar.contains("[bob(+jack)]"),
            "an identity field gave way before the status did (#771):\n{bar:?}"
        );
    }

    /// #738: a click must step over the prompt lead the ACTIVE theme actually paints. The default
    /// `❯ ` is two cells, so column 5 of `hello` is index 3 — the behaviour #200 shipped.
    #[test]
    fn click_composer_offsets_the_default_chevron_lead() {
        let ui = TuiUi::new(TestBackend::new(40, 8));
        ui.set_composer("hello");
        ui.click_composer(5);
        assert_eq!(ui.composer_cursor_col(), 3, "`❯ ` is two cells");
        // And the parked cursor agrees: two cells in, plus the caret.
        let _ = frame(&ui);
        assert_eq!(cursor_pos(&ui).0, 2 + 3);
    }

    /// #772 §3: the `irc` bar answers *what* is running, not only how many.
    ///
    /// The defect this fixes: `[Act: N]` folded tools, agents, shells and monitors into one total, so
    /// a background shell and a running sub-agent looked identical. Here every kind is live at once
    /// and each is expected by name; then the shell and monitor finish and their counts must leave
    /// the field while the agent stays, because a kind with nothing running may not keep a `0` slot.
    #[tokio::test]
    async fn irc_act_field_names_every_running_kind_and_drops_the_idle_ones() {
        let ui = TuiUi::new(TestBackend::new(140, 12));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        // A quiet session draws no `Act` field at all (#738's silence rule).
        assert!(
            !frame(&ui).contains("run:"),
            "an idle irc bar must carry no Act field"
        );

        ui.emit(UiEvent::ToolCallStarted {
            call_id: "t1".into(),
        })
        .await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "a1".into(),
            kind: "general-purpose".into(),
            label: "audit the gate".into(),
        })
        .await;
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 2,
            rows: vec![
                shell_row("s1", "SHELL_ROW_LINT"),
                shell_row("s2", "SHELL_ROW_BUILD"),
            ],
        })
        .await;
        ui.emit(UiEvent::MonitorsChanged {
            count: 1,
            rows: vec![monitor_row("m1", "CI_WATCH", 5)],
        })
        .await;

        let busy = frame(&ui);
        let bar = busy
            .lines()
            .find(|line| line.contains("bob(+jack)"))
            .unwrap_or_else(|| panic!("irc bar missing:\n{busy}"))
            .to_string();
        assert!(
            bar.contains("run: 1 tool, 1 agent, 2 sh, 1 mon"),
            "the bar must name every running kind (#772 §3):\n{bar:?}"
        );

        // Both shells and the watch finish: their kinds leave the field, the agent and the tool
        // call stay. A kind with nothing running must not linger as `0 sh`.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 0,
            rows: Vec::new(),
        })
        .await;
        ui.emit(UiEvent::MonitorsChanged {
            count: 0,
            rows: Vec::new(),
        })
        .await;
        let quiet = frame(&ui);
        let bar = quiet
            .lines()
            .find(|line| line.contains("bob(+jack)"))
            .unwrap_or_else(|| panic!("irc bar missing:\n{quiet}"))
            .to_string();
        assert!(
            bar.contains("run: 1 tool, 1 agent"),
            "the surviving kinds must still be named:\n{bar:?}"
        );
        assert!(
            !bar.contains(" sh") && !bar.contains(" mon"),
            "a finished kind must leave the field, not read `0`:\n{bar:?}"
        );
    }

    /// #913: the `run:` cell that says something is running is the one place the operator looks
    /// when they cannot find it, and it named no key at all. It now carries the LIVE binding —
    /// renamed by a rebind, dropped when the action is unbound (T-50).
    #[tokio::test]
    async fn irc_act_field_names_the_live_background_key() {
        let ui = TuiUi::new(TestBackend::new(140, 12));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![shell_row("s1", "SHELL_KEY_FIELD")],
        })
        .await;
        let bar_of = |screen: String| {
            screen
                .lines()
                .find(|line| line.contains("bob(+jack)"))
                .map(ToString::to_string)
                .unwrap_or_else(|| panic!("irc bar missing:\n{screen}"))
        };
        let bar = bar_of(frame(&ui));
        assert!(
            bar.contains("run: 1 sh (^B)"),
            "the cell that says work is running must name the key that shows it (#913):\n{bar:?}"
        );

        // A rebind renames it: the drawn key is never the literal `^B`.
        let mut rebound = crate::keymap::Keymap::defaults();
        rebound.bind_composer(
            ComposerKey::ToggleBackgroundTasks,
            Key::parse("ctrl+n").expect("ctrl+n"),
        );
        ui.set_keymap(rebound);
        let bar = bar_of(frame(&ui));
        assert!(
            bar.contains("run: 1 sh (^N)"),
            "the key comes from the live table, not a hard-coded ^B (T-50):\n{bar:?}"
        );
        assert!(!bar.contains("^B"), "the old key must be gone:\n{bar:?}");

        // Unbound: the counts still draw, and no dead chord is advertised.
        let mut unbound = crate::keymap::Keymap::defaults();
        unbound.unbind_composer(ComposerKey::ToggleBackgroundTasks);
        ui.set_keymap(unbound);
        let bar = bar_of(frame(&ui));
        // The chip must close straight after the text. A bare `(` on the row is no test: the mode
        // cell `bob(+jack)` carries one whether or not a key is drawn.
        assert!(
            bar.contains("run: 1 sh]"),
            "an unbound action draws the field without a key:\n{bar:?}"
        );
    }

    /// #913: the `run:` chip is a CLICK TARGET for the panel — the key it names and the click are
    /// one control. The rect is published from the painted row, so a press on a cell the bar never
    /// drew (an idle session, or below the chip) still falls through to the other handlers.
    #[tokio::test]
    async fn clicking_the_run_chip_opens_the_background_panel() {
        let ui = TuiUi::new(TestBackend::new(140, 12));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![shell_row("s1", "SHELL_CLICK_ME")],
        })
        .await;
        // Draw once so the chip cell is published; nothing is open before the click.
        let _ = frame(&ui);
        assert!(
            !ui.background_list_open(),
            "the panel must not be open before the click"
        );
        let chip = ui
            .background_chip_rect
            .lock()
            .unwrap()
            .expect("the drawn chip has no click cell");
        assert!(chip.width > 0, "the chip cell has no width");

        ui.on_mouse(MouseHint::Down(chip.x, chip.y));
        assert!(
            ui.background_list_open(),
            "a click on the run chip did not open the background panel"
        );
        // The panel is open, so the click was consumed rather than starting a text selection.
        assert!(
            ui.selection.lock().unwrap().is_none(),
            "the chip is a control, so a press on it must not begin a selection"
        );

        // A cell just past the chip's right edge is NOT the chip: the rect is exact, not the row.
        let ui2 = TuiUi::new(TestBackend::new(140, 12));
        ui2.set_theme(Theme::irc());
        ui2.set_nick("bob");
        ui2.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui2.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![shell_row("s1", "SHELL_CLICK_ME")],
        })
        .await;
        let _ = frame(&ui2);
        let chip = ui2.background_chip_rect.lock().unwrap().expect("no chip");
        ui2.on_mouse(MouseHint::Down(chip.x + chip.width + 20, chip.y));
        assert!(
            !ui2.background_list_open(),
            "a press well past the chip must not open the panel"
        );
    }

    /// #133: with the turn idle but a shell still running, the footer chip's dots must MOVE — a
    /// static bar is exactly what the issue is about. Pinned to `elapsed_pin`, so the same clock
    /// reading must give the same mark and 120 ms on must give the next one; nothing else on the
    /// chip changes, so the count, the key and the click target all survive the added dot.
    #[tokio::test]
    async fn an_idle_chip_steps_its_dots_while_a_shell_runs() {
        let ui = TuiUi::new(TestBackend::new(140, 12));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        // No `TurnStarted`: the operator is idle and only the shell continues, the case the issue
        // names. Only background work may animate this bar.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![shell_row("s1", "SHELL_DOTS")],
        })
        .await;
        assert!(ui.chip_animating(), "a live shell must arm the dots");

        let bar_at = |ms: u64| {
            *ui.elapsed_pin.lock().unwrap() = Some(ms);
            let screen = frame(&ui);
            // `bob(+jack)`, not `bob`: the composer row opens `[bob] >` and is drawn ABOVE the
            // status bar, so a bare `bob` matches that row first and never reaches the chip.
            screen
                .lines()
                .find(|line| line.contains("bob(+jack)"))
                .map(ToString::to_string)
                .unwrap_or_else(|| panic!("irc bar missing:\n{screen}"))
        };
        let first = bar_at(1_000);
        assert!(
            first.contains("run: 1 sh"),
            "the chip must still read as a running shell:\n{first:?}"
        );
        assert!(
            first.contains(&format!("{} run: 1 sh", crate::status::spinner_mark(1_000))),
            "the dot must ride inside the chip:\n{first:?}"
        );
        // One 120 ms glyph step later the mark has advanced — the dots are moving, not frozen.
        // Guarded on the marks themselves: a parallel test may hold `JACK_SPINNER=static`, which
        // pins one glyph and legitimately steps nothing.
        let next = bar_at(1_120);
        if crate::status::spinner_mark(1_000) == crate::status::spinner_mark(1_120) {
            assert_eq!(first, next, "a static spinner must not step");
        } else {
            assert_ne!(
                first, next,
                "the chip's dots must step with the clock, not stand still"
            );
        }
        assert!(
            next.contains(&format!("{} run: 1 sh", crate::status::spinner_mark(1_120))),
            "the mark must advance within the chip:\n{next:?}"
        );

        // The click target still covers the chip even though the mark now precedes `run: `.
        let chip = ui
            .background_chip_rect
            .lock()
            .unwrap()
            .expect("the drawn chip has no click cell");
        ui.on_mouse(MouseHint::Down(chip.x, chip.y));
        assert!(
            ui.background_list_open(),
            "a click on the first cell of an animating chip must still open the panel"
        );
    }

    /// #133: the dots are for WORK — a waiting monitor alone must leave the chip exactly as #913
    /// drew it, and must not arm the idle loop's fast tick, because a watch can live for hours and
    /// a chip that never stops says nothing.
    #[tokio::test]
    async fn a_waiting_monitor_alone_animates_no_dots() {
        let ui = TuiUi::new(TestBackend::new(140, 12));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        *ui.elapsed_pin.lock().unwrap() = Some(1_000);
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 0,
            rows: Vec::new(),
        })
        .await;
        ui.emit(UiEvent::MonitorsChanged {
            count: 1,
            rows: vec![monitor_row("m1", "CI", 30)],
        })
        .await;
        assert!(
            !ui.chip_animating(),
            "a waiting monitor must not arm the dots"
        );

        let screen = frame(&ui);
        // Same `bob(+jack)` discriminator: `bob` alone matches the composer row above the bar.
        let bar = screen
            .lines()
            .find(|line| line.contains("bob(+jack)"))
            .unwrap_or_else(|| panic!("irc bar missing:\n{screen}"));
        assert!(
            bar.contains("run: 1 mon"),
            "the monitor still draws:\n{bar:?}"
        );
        assert!(
            !bar.contains(&format!(
                "{} run: 1 mon",
                crate::status::spinner_mark(1_000)
            )),
            "a monitor alone must draw no mark:\n{bar:?}"
        );
    }

    /// #772: one background **shell** row — a `run_in_background` shell, which the bar counts under
    /// `sh` and the panel opens as a tail.
    fn shell_row(id: &str, label: &str) -> crate::BackgroundTaskRow {
        crate::BackgroundTaskRow {
            id: id.into(),
            label: label.into(),
            agent_type: None,
            activity: "cargo clippy".into(),
            status: "running".into(),
            kind: crate::KIND_SHELL.into(),
            elapsed_secs: Some(3),
            output_path: Some(std::path::PathBuf::from("/tmp/s.log")),
        }
    }

    /// #738 regression: under the opt-in `irc` theme the lead is `[<nick>] > `, not `❯ `. The
    /// click hit test and the parked cursor both hard-coded 2 cells, so a click on the first
    /// character landed well past it and the caret blinked two cells into the label's own glyphs.
    #[test]
    fn irc_lead_width_offsets_both_the_click_and_the_parked_cursor() {
        let ui = TuiUi::new(TestBackend::new(60, 10));
        ui.set_theme(Theme::irc());
        ui.set_nick("bob");
        ui.set_composer("hello");
        let lead = crate::irc::prompt_label("bob").chars().count() as u16;
        assert_eq!(lead, 8, "`[bob] > ` is eight cells");

        // A click on the third character lands on index 3, not on whatever 2-cells would give.
        ui.click_composer(lead + 3);
        assert_eq!(
            ui.composer_cursor_col(),
            3,
            "the click must step over the whole `[bob] > ` label"
        );

        // A click INSIDE the label clamps to the start instead of going past the text's head.
        ui.click_composer(lead - 1);
        assert_eq!(
            ui.composer_cursor_col(),
            0,
            "a click in the label is index 0"
        );

        // The caret the frame parks agrees with the click model: it sits after the label.
        ui.click_composer(lead + 3);
        let _ = frame(&ui);
        assert_eq!(
            cursor_pos(&ui).0,
            lead + 3,
            "the caret must sit after the label, not two cells into it"
        );
    }

    /// #354 (T-42 §9.2): a leading `!` is **shell mode**, and the composer prompt becomes a
    /// shell-form lead (`user〄host:~/cwd$ `) instead of the ordinary `❯ `. The rule must match
    /// the key reader's routing exactly — leading whitespace included — so the prompt can never
    /// show a mode the dispatcher would not take. Read the rendered row, not just the helper, so
    /// a future refactor that stops painting the shell form fails here.
    #[test]
    fn shell_mode_shows_the_shell_form_prompt_and_clears_on_backspace() {
        let ui = TuiUi::new(TestBackend::new(140, 10));
        ui.set_nick("sniffski");
        let home = ui.home.clone().unwrap_or_else(std::env::temp_dir);
        let cwd = home.join("projects").join("jack");
        ui.set_cwd(cwd.clone());
        let home_display = if ui.home.is_some() {
            "~/projects/jack".to_string()
        } else {
            cwd.display().to_string()
        };
        let shell_lead = format!(
            "sniffski\u{3004}{}:{}$ ",
            ui.hostname, home_display
        );
        let composer_text = |ui: &TuiUi<TestBackend>| {
            ui.draw();
            let term = ui.terminal.lock().unwrap();
            let buf = term.backend().buffer();
            (0..buf.area.height)
                .map(|y| {
                    (0..buf.area.width)
                        .map(|x| buf[(x, y)].symbol())
                        .collect::<String>()
                })
                .find(|line| {
                    line.contains('\u{276f}') || line.contains('\u{3004}')
                })
                .unwrap_or_default()
        };

        let normal = composer_text(&ui);
        assert!(
            normal.contains('\u{276f}'),
            "an empty composer keeps the ordinary prompt:\n{normal:?}"
        );
        assert!(
            !normal.contains('\u{3004}'),
            "the shell separator must not be drawn outside shell mode:\n{normal:?}"
        );

        ui.set_composer("!echo hi");
        let shell = composer_text(&ui);
        assert!(
            shell.contains(&shell_lead),
            "a `!` line must show the shell-form prompt `{shell_lead}`:\n{shell:?}"
        );
        assert!(
            shell.contains("echo hi"),
            "the mode-switching `!` is hidden and the command remains:\n{shell:?}"
        );
        assert!(
            !shell.contains('\u{276f}'),
            "the ordinary chevron must be replaced in shell mode:\n{shell:?}"
        );

        ui.set_composer("  !ls");
        let indented = composer_text(&ui);
        assert!(
            indented.contains(&shell_lead) && indented.contains("ls"),
            "leading whitespace still selects shell mode (the dispatcher trims too):\n{indented:?}"
        );

        ui.set_composer("say !hi");
        let ordinary = composer_text(&ui);
        assert!(
            ordinary.contains('\u{276f}') && !ordinary.contains('\u{3004}'),
            "a `!` later in the line is ordinary text, not a mode switch:\n{ordinary:?}"
        );

        // Deleting the leading `!` flips back to the ordinary prompt at once.
        ui.set_composer("echo hi");
        let back = composer_text(&ui);
        assert!(
            back.contains('\u{276f}') && !back.contains('\u{3004}'),
            "removing the `!` must switch back to the normal prompt:\n{back:?}"
        );
    }

    /// T-10: the caret model places the caret **mid-text**. `set_composer_caret` is what the key
    /// reader uses after a `Left`/`Home`/word move, so the rendered cursor reflects the model —
    /// not merely the text's end, which is all `set_composer` ever did.
    #[test]
    fn set_composer_caret_places_the_caret_mid_text() {
        let ui = TuiUi::new(TestBackend::new(40, 8));
        ui.set_composer_caret("hello", 2);
        assert_eq!(ui.composer_cursor_col(), 2, "mid-text caret (T-10)");
        // The tail-parking path (accept / click / clear) still parks at the end.
        ui.set_composer("hi");
        assert_eq!(ui.composer_cursor_col(), 2);
    }

    /// #213 (T-53): the completion dropdown tracks the composer and accepts a selection; a
    /// non-slash composer closes it, so `slash_accept` is a no-op there (Enter must submit).
    #[test]
    fn slash_dropdown_tracks_the_composer_and_accepts() {
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.set_composer("/q");
        // `/review-queue` also contains a `q`, so it is offered too; the first row is `/quit`.
        assert_eq!(ui.slash_menu_matches(), vec!["/quit", "/review-queue"]);
        assert_eq!(ui.slash_accept().as_deref(), Some("/quit"));
        ui.set_composer("hello");
        assert!(
            ui.slash_menu_matches().is_empty(),
            "a non-slash closes the dropdown"
        );
        assert_eq!(ui.slash_accept(), None);
    }

    /// #350: a session-loaded (`--plugin-dir`) command is annotated with its OWN description and
    /// argument-hint in the dropdown — not the generic "a command this session loads" placeholder.
    #[test]
    fn a_loaded_plugin_command_shows_its_own_description_and_usage() {
        let ui = TuiUi::new(TestBackend::new(80, 16));
        ui.set_plugin_commands(vec![crate::slash_menu::LoadedCommand {
            name: "/probeplug:probe-cmd".to_string(),
            description: "PROBEDESCZZZ".to_string(),
            usage: Some("/probeplug:probe-cmd [--fix]".to_string()),
        }]);
        ui.set_composer("/probeplug");
        assert_eq!(
            ui.slash_menu_matches(),
            vec!["/probeplug:probe-cmd".to_string()],
            "the loaded command is offered"
        );
        let text = frame(&ui);
        assert!(
            text.contains("PROBEDESCZZZ"),
            "the command's own description must be drawn, not a placeholder:\n{text}"
        );
        assert!(
            text.contains("[--fix]"),
            "the expanded row shows the argument-hint usage:\n{text}"
        );
        assert!(
            !text.contains("a command this session loads"),
            "the placeholder must be gone:\n{text}"
        );
    }

    /// #350: a loaded command with no frontmatter description still shows its first body line —
    /// the fallback order is applied before the descriptor reaches the menu.
    #[test]
    fn a_loaded_plugin_command_without_a_description_shows_its_body_line() {
        let ui = TuiUi::new(TestBackend::new(80, 16));
        ui.set_plugin_commands(vec![crate::slash_menu::LoadedCommand {
            name: "/probeplug:bare".to_string(),
            description: "BODYLINEZZZ".to_string(),
            usage: None,
        }]);
        ui.set_composer("/bare");
        let text = frame(&ui);
        assert!(text.contains("BODYLINEZZZ"), "body line drawn:\n{text}");
        assert!(
            !text.contains("a command this session loads"),
            "placeholder gone:\n{text}"
        );
    }

    /// #213 (T-54): the file-path source — an `@`/path-like trailing token opens the dropdown on
    /// the cwd's entries, a directory completes to its `/` prefix, and a slash command is
    /// unaffected (the two sources never shadow each other).
    #[test]
    fn path_token_opens_the_dropdown_against_the_cwd() {
        let dir = std::env::temp_dir().join(format!("jack-tui-pc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(dir.join("src"));
        let _ = std::fs::write(dir.join("Cargo.toml"), "x");
        let ui = TuiUi::new(TestBackend::new(60, 12));
        ui.set_cwd(dir.clone());
        // `@sr` → the directory `src/` (single match).
        ui.set_composer("@sr");
        assert_eq!(ui.slash_menu_matches(), vec!["@src/".to_string()]);
        assert_eq!(ui.slash_accept().as_deref(), Some("@src/"));
        // The command source is unaffected by a set cwd.
        ui.set_composer("/q");
        assert_eq!(
            ui.slash_menu_matches(),
            vec!["/quit".to_string(), "/review-queue".to_string()]
        );
        // Accept replaces ONLY the trailing token, keeping the prose before it.
        ui.set_composer("look @Car");
        assert_eq!(ui.slash_accept().as_deref(), Some("look @Cargo.toml"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The foreground of a thinking glyph in the current frame — the dimmed-reasoning pin. The
    /// collapsed row carries [`THINK_GLYPH`] (`▸`); an expanded block's rows carry the `⋯` prefix.
    fn thinking_glyph_fg(ui: &TuiUi<TestBackend>, glyph: char) -> Color {
        ui.draw();
        let term = ui.terminal.lock().unwrap();
        let buf = term.backend().buffer();
        let needle = glyph.to_string();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                if buf[(x, y)].symbol() == needle {
                    return buf[(x, y)].fg;
                }
            }
        }
        panic!("the thinking glyph `{glyph}` is not drawn");
    }

    /// T-24 × #358: reasoning renders **dimmed**, arrives **collapsed** as one summary row, and the
    /// toggle rewrites the rendered rows. The assertion reads the frame (the glyph's colour, the row
    /// text) rather than a helper, so a toggle that stops repainting fails here — the #145/T-50
    /// dead-key discipline.
    #[tokio::test]
    async fn thinking_renders_dimmed_and_can_be_collapsed() {
        let ui = TuiUi::new(TestBackend::new(60, 16));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ThinkingDelta {
            turn: 1,
            text: "pondering the question\nchecking the edge case".to_string(),
        })
        .await;

        // #358: collapsed by DEFAULT — one dim `▸ thought Ns` row while the reasoning streams.
        assert!(ui.thinking_collapsed(), "reasoning starts collapsed");
        let streaming = frame(&ui);
        assert!(
            !streaming.contains("pondering the question"),
            "a collapsed block hides its text while streaming: {streaming:?}"
        );
        assert!(
            streaming.contains("thought"),
            "the collapsed row names the block: {streaming:?}"
        );
        assert_eq!(
            thinking_glyph_fg(&ui, THINK_GLYPH),
            Theme::dark().resolve(Token::DimDetail),
            "reasoning is dimmed detail text, not ordinary assistant text"
        );

        // Expand: the block returns, and only once (in-place, not appended).
        ui.toggle_thinking();
        let expanded = frame(&ui);
        assert!(!ui.thinking_collapsed());
        assert!(
            expanded.contains("pondering the question"),
            "expanding restores the text: {expanded:?}"
        );
        assert_eq!(
            expanded.matches("pondering the question").count(),
            1,
            "the block is re-rendered in place: {expanded:?}"
        );
        assert_eq!(
            thinking_glyph_fg(&ui, '\u{22ef}'),
            Theme::dark().resolve(Token::DimDetail),
            "expanded reasoning rows carry the dim detail colour"
        );

        // Collapse again mid-stream: the same rows become one summary line.
        ui.toggle_thinking();
        let collapsed = frame(&ui);
        assert!(ui.thinking_collapsed());
        assert!(
            !collapsed.contains("pondering the question"),
            "a collapsed block hides its text: {collapsed:?}"
        );

        // Done draws the WHOLE buffer (expanded, so the streaming clip's hidden tail appears), then
        // the toggle rewrites the **committed** block from its recorded row range.
        ui.toggle_thinking();
        ui.emit(UiEvent::ThinkingDone { turn: 1 }).await;
        let done = frame(&ui);
        assert!(done.contains("checking the edge case"), "{done:?}");
        ui.toggle_thinking();
        let committed = frame(&ui);
        assert!(
            !committed.contains("checking the edge case"),
            "a finished block collapses too: {committed:?}"
        );
        assert!(
            committed.contains("thought"),
            "the finished block keeps its one-row summary: {committed:?}"
        );
    }

    /// T-24 × #358: the answer is drawn **below** the committed reasoning block, and committing the
    /// block does not let the assistant's in-place re-render reclaim (or duplicate) its rows. #358
    /// leaves the block collapsed, so the row order is measured with the block expanded.
    #[tokio::test]
    async fn the_answer_is_drawn_below_the_committed_thinking_block() {
        let ui = TuiUi::new(TestBackend::new(60, 16));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ThinkingDelta {
            turn: 1,
            text: "reasoning-here\n".to_string(),
        })
        .await;
        ui.emit(UiEvent::ThinkingDone { turn: 1 }).await;

        // Collapsed by default: the chat keeps the one-row summary, not the reasoning text.
        let collapsed = frame(&ui);
        assert!(
            !collapsed.contains("reasoning-here"),
            "a committed block stays collapsed by default: {collapsed:?}"
        );
        assert!(
            collapsed.contains("thought"),
            "the committed block keeps its one-row summary: {collapsed:?}"
        );

        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "the answer".to_string(),
        })
        .await;
        ui.toggle_thinking();
        let text = frame(&ui);
        let reasoning = text
            .find("reasoning-here")
            .expect("reasoning is drawn when expanded");
        let answer = text.find("the answer").expect("the answer is drawn");
        assert!(reasoning < answer, "thinking precedes the answer: {text:?}");
        assert_eq!(
            text.matches("reasoning-here").count(),
            1,
            "the assistant re-render must not duplicate the committed block: {text:?}"
        );
    }

    // --- #478: a streamed turn must not paint one frame per delta ------------------------------

    /// #478: a burst of streamed deltas paints on the **frame budget**, not once per delta.
    ///
    /// The measured cost of a frame is text measurement (`heights` re-measures every transcript
    /// line, `paint_transcript_pane` re-wraps the visible rows), and `emit` used to pay it per
    /// event — so main-thread CPU was linear in the model's delta rate and a fast stream burned
    /// ~99% of a core. With a budget installed the burst paints one frame; every delta is still
    /// applied to the transcript, so the frame that *does* paint carries all of them.
    ///
    /// This is the guard: delete the budget check in `paint` and the count becomes 64, not 1.
    #[tokio::test]
    async fn a_streamed_delta_burst_paints_on_the_frame_budget_not_per_event() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        // Longer than this test can run, so exactly one delta may paint and the count needs no
        // sleep to be deterministic.
        ui.set_frame_budget(Some(Duration::from_secs(3600)));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        let before = ui.frames_painted();
        for _ in 0..64 {
            ui.emit(UiEvent::AssistantTextDelta {
                turn: 1,
                text: "x".to_string(),
            })
            .await;
        }
        let painted = ui.frames_painted() - before;
        assert_eq!(
            painted, 1,
            "64 streamed deltas must paint at most one budgeted frame, painted {painted}"
        );
        // The skipped frames must not have dropped the text: `emit` applied every delta to the
        // buffer, and only the paint was held. (Asserted on the buffer, not the transcript — while
        // streaming, `render_assistant` clips the incomplete tail, so the transcript can legitimately
        // still be empty.)
        assert_eq!(
            ui.assistant_buf.lock().unwrap().len(),
            64,
            "every delta must reach the state even though only one frame painted"
        );
    }

    /// #478: the frame budget must bound the WORK, not only the paint.
    ///
    /// The budget above stopped a burst from painting 64 frames, but the expensive part —
    /// re-rendering the whole in-flight message and rebuilding the transcript — still ran in the
    /// delta arm on every event, and the held frames threw the result away. So main-thread CPU
    /// stayed linear in the delta rate while the frame COUNT was flat, which is exactly what the
    /// reported burn looked like.
    ///
    /// The deferral is the fix: a delta raises a flag and the render happens where the paint does.
    /// This is the guard — restore `renders.fetch_add` to the delta arm (or call
    /// `render_assistant` there again) and it reads 64, not 1.
    #[tokio::test]
    async fn a_streamed_delta_burst_renders_on_the_frame_budget_not_per_event() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.set_frame_budget(Some(Duration::from_secs(3600)));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        let before = ui.renders();
        for _ in 0..64 {
            ui.emit(UiEvent::AssistantTextDelta {
                turn: 1,
                text: "x".to_string(),
            })
            .await;
        }
        let rendered = ui.renders() - before;
        assert_eq!(
            rendered, 1,
            "64 streamed deltas must re-render the message at most once, rendered {rendered}"
        );
        // ...and the text still arrives: the deferred render reads the same buffer, so the single
        // frame that does paint carries every delta the budget held.
        assert_eq!(
            ui.assistant_buf.lock().unwrap().len(),
            64,
            "the deferral must not drop a delta's text"
        );
    }

    /// #478: a streaming frame must re-wrap only the lines that changed, not the history.
    ///
    /// The version key alone made every streaming delta a cache miss, because every delta bumps the
    /// version — so the frames that arrive most often were the ones that re-measured the longest
    /// transcript. That is the scaling term the render counter cannot see: it was flat in the delta
    /// rate while staying linear in the conversation length. Reuse the proven-good prefix and this
    /// burst re-wraps a handful of rows instead of the whole pane; make every bump a full
    /// invalidation again and it re-wraps all of them.
    #[tokio::test]
    async fn a_streamed_delta_burst_re_wraps_only_the_changed_tail() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        for i in 0..60 {
            ui.push_line(format!("prior line {i}"));
        }
        ui.draw();
        let history = ui.transcript.lock().unwrap().len();
        assert_eq!(history, 60);
        assert!(
            ui.heights_measured() >= 60,
            "the first frame must measure the history once, measured {}",
            ui.heights_measured()
        );

        // NO frame budget here: every delta paints, so every frame runs `heights()`. That is what
        // makes this a gate on the CACHE rather than on the paint — the version bumps on every
        // delta, so on the old code each of these frames re-wrapped the whole 60-line history.
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        let before = ui.heights_measured();
        let deltas = 20;
        for _ in 0..deltas {
            ui.emit(UiEvent::AssistantTextDelta {
                turn: 1,
                text: "x".to_string(),
            })
            .await;
        }
        let re_wrapped = ui.heights_measured() - before;
        assert!(
            ui.frames_painted() > 0,
            "the deltas must have painted, or this is not testing the cache"
        );
        // A full rebuild every frame would be at least `deltas * history`; reusing the proven
        // prefix makes it the size of the in-flight block (a row or two per frame). Half the
        // full-rebuild cost is a wide margin that still fails loudly if the reuse is removed.
        let full_rebuild_cost = (deltas as u64) * (history as u64);
        assert!(
            re_wrapped < full_rebuild_cost / 2,
            "streaming frames must re-measure the changed tail, not the whole history: \
             re-wrapped {re_wrapped} rows over {deltas} frames against a {history}-row history \
             (a full rebuild would be {full_rebuild_cost})"
        );
        // ...and the cache must still be RIGHT: it agrees with a from-scratch measurement AT THE
        // SAME WIDTH, so the reuse path (the one this test just drove) is what produced it. The
        // first call establishes the width-80 table; the append then forces a reuse, and the second
        // call must match a full rebuild rather than merely repeat a full rebuild.
        let width = 80;
        ui.heights(width);
        ui.push_line("one more row after the burst");
        let cached = ui.heights(width);
        let fresh: Vec<u16> = ui
            .transcript
            .lock()
            .unwrap()
            .iter()
            .map(|line| wrapped_height(line, width))
            .collect();
        assert_eq!(
            cached.len(),
            ui.transcript.lock().unwrap().len(),
            "the cached table must cover the whole transcript"
        );
        assert_eq!(
            cached, fresh,
            "the reused prefix plus the re-wrapped tail must equal a full rebuild"
        );
    }

    /// #692: a frame that changed nothing must not copy the transcript.
    ///
    /// `draw` cloned both tables on every frame and painted only the visible window, so an idle
    /// lane — or a lead whose children are running — paid for its whole history several times a
    /// second to render the same rows. The snapshot is keyed on `transcript_version`, which every
    /// mutation bumps, so the second frame must hand back the SAME allocation; a mutation must
    /// invalidate it and the next frame must see the new row.
    #[test]
    fn an_unchanged_frame_reuses_the_transcript_snapshot() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.push_line("first");
        let (rows, _) = ui.snapshot();
        let again = ui.snapshot().0;
        assert!(
            Arc::ptr_eq(&rows, &again),
            "an unchanged frame must reuse the snapshot, not re-copy the history"
        );
        // A real mutation bumps the version, so the next frame must NOT reuse the stale table.
        ui.push_line("second");
        let (grown, _) = ui.snapshot();
        assert!(
            !Arc::ptr_eq(&rows, &grown),
            "an appended row must invalidate the snapshot"
        );
        assert_eq!(grown.len(), 2, "the new snapshot must see the appended row");
    }

    /// #478: reusing the cached prefix must never change the answer, across appends, an in-place
    /// block rewrite and a resize — the three ways the table is invalidated.
    #[tokio::test]
    async fn the_incremental_height_cache_equals_a_full_rebuild() {
        let ui = TuiUi::new(TestBackend::new(40, 24));
        for i in 0..30 {
            ui.push_line(format!("line {i} {}", "word ".repeat(i % 7)));
        }
        let width = 40u16;
        let first = ui.heights(width);
        assert_eq!(first.len(), 30);

        // Appends extend a populated cache rather than corrupting it — and the extended table must
        // still equal a full rebuild, which is the property the reuse path has to preserve.
        for i in 0..10 {
            ui.push_line(format!("more {i} {}", "wrap ".repeat(i)));
        }
        let grown = ui.heights(width);
        assert_eq!(grown.len(), ui.transcript.lock().unwrap().len());
        let grown_fresh: Vec<u16> = ui
            .transcript
            .lock()
            .unwrap()
            .iter()
            .map(|line| wrapped_height(line, width))
            .collect();
        assert_eq!(
            grown, grown_fresh,
            "reusing the appended-to prefix must equal a full rebuild"
        );

        // A middle block rewritten in place (what `toggle_run`/`toggle_think` do).
        ui.splice_block(
            5,
            2,
            &[Line::from("rewritten a lot a lot a lot a lot a lot")],
        );
        let rewritten = ui.heights(width);
        let fresh: Vec<u16> = ui
            .transcript
            .lock()
            .unwrap()
            .iter()
            .map(|line| wrapped_height(line, width))
            .collect();
        assert_eq!(
            rewritten, fresh,
            "the incremental cache must equal a full rebuild after an in-place rewrite"
        );

        // A resize must not reuse heights measured at the old width.
        let narrow = ui.heights(20);
        let fresh_narrow: Vec<u16> = ui
            .transcript
            .lock()
            .unwrap()
            .iter()
            .map(|line| wrapped_height(line, 20))
            .collect();
        assert_eq!(
            narrow, fresh_narrow,
            "a narrower pane must re-measure every row"
        );
    }

    /// #478: with no budget installed every event paints, so the `TestBackend` tests above keep
    /// observing each event land.
    #[tokio::test]
    async fn without_a_frame_budget_every_event_paints() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        let before = ui.frames_painted();
        for _ in 0..4 {
            ui.emit(UiEvent::AssistantTextDelta {
                turn: 1,
                text: "x".to_string(),
            })
            .await;
        }
        assert_eq!(
            ui.frames_painted() - before,
            4,
            "no budget means no coalescing"
        );
    }

    /// #478: a held frame is OWED, and the driver's tick pays it.
    ///
    /// The budget alone is not a fix: a held delta leaves the terminal showing the frame BEFORE
    /// it, and on a slow stream the next event can be seconds away. That is exactly how the pty
    /// gate failed — it waited for a line that was in the state but had never been painted, read
    /// the older frame, and saw the withheld partial line still on screen. So a delta inside the
    /// budget must raise `stream_frame_pending`, and `tick` must clear it BY PAINTING.
    ///
    /// This is the guard for the second half: make `tick` a bare `draw()` again and the owed text
    /// never reaches the frame, so the assertion on the painted buffer fails.
    #[tokio::test]
    async fn a_held_delta_owes_a_frame_that_the_tick_paints() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        // Long enough that the second delta cannot paint a frame of its own.
        ui.set_frame_budget(Some(Duration::from_secs(3600)));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            // A COMPLETE line, because the streaming tail is clipped (T-18) and an unterminated
            // line would never be drawn at all — the assertion is about the paint, not the clip.
            text: "OWED_FRAME_TEXT\n".to_string(),
        })
        .await;
        assert!(
            !ui.stream_frame_pending(),
            "the first delta is outside the budget and must have painted its own frame"
        );
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "HELD_LINE_TEXT\n".to_string(),
        })
        .await;
        assert!(
            ui.stream_frame_pending(),
            "a delta inside the frame budget must owe a frame instead of painting one"
        );
        assert!(
            !painted(&ui).contains("HELD_LINE_TEXT"),
            "a held delta must not have painted, or the budget is not being applied: {:?}",
            painted(&ui)
        );
        ui.tick();
        assert!(
            !ui.stream_frame_pending(),
            "the tick must pay the owed frame"
        );
        let shown = painted(&ui);
        assert!(
            shown.contains("HELD_LINE_TEXT"),
            "the tick did not paint the held delta, so the streamed text lags its arrival: \
             {shown:?}"
        );
    }

    // --- #472: a busy child must not paint one frame per event --------------------------------

    /// #472: a child's own streamed text paints on the **frame budget**, not once per delta.
    ///
    /// #472 fixed the child panel's SHAPE (compact rows, no erase per child frame, no blank gap)
    /// and #440 bounded the erase cadence, but the child's high-frequency events still reached
    /// `paint(false)`: a busy child's answer streams in hundreds of `AgentTextDelta`s and each one
    /// painted a whole frame, so the panel updated as many times a second as the child produced
    /// tokens. That is the flapping the issue still reports.
    ///
    /// The budget is the fix, exactly as for the lead's deltas (#478): every delta is applied to
    /// the child's transcript and only the PAINT is held, so the frame that does paint carries all
    /// of them. This is the acceptance gate — leave `AgentTextDelta` out of the budgeted set in
    /// `emit` and the count is 64, not 1.
    #[tokio::test]
    async fn a_child_delta_burst_paints_on_the_frame_budget_not_per_event() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        // Longer than this test can run, so exactly one delta may paint and the count needs no
        // sleep to be deterministic.
        ui.set_frame_budget(Some(Duration::from_secs(3600)));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        let before = ui.frames_painted();
        for _ in 0..64 {
            ui.emit(UiEvent::AgentTextDelta {
                agent_id: "spawn-1".into(),
                text: "x".to_string(),
            })
            .await;
        }
        let painted = ui.frames_painted() - before;
        assert_eq!(
            painted, 1,
            "64 child deltas must paint at most one budgeted frame, painted {painted}"
        );
        // A held frame must not drop the child's text: every delta reached its buffer, and the one
        // frame that painted carries all of them.
        let transcripts = ui.agent_transcripts.lock().unwrap();
        let transcript = transcripts.get("spawn-1").expect("child transcript");
        assert_eq!(
            transcript.assistant_buf.len(),
            64,
            "every child delta must reach the state even though only one frame painted"
        );
    }

    /// #472: the child's TOOL-CALL stream is held to the same budget.
    ///
    /// A busy child emits `AgentToolCall` several times a second — the panel in the issue moves on
    /// every one — so the same law applies: the tool list and its count are state, the frame is the
    /// budget's. The row still ends up right, because the frame that paints carries the count the
    /// child actually reached.
    #[tokio::test]
    async fn a_child_tool_call_burst_paints_on_the_frame_budget_not_per_event() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.set_frame_budget(Some(Duration::from_secs(3600)));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        let before = ui.frames_painted();
        for n in 0..16 {
            ui.emit(UiEvent::AgentToolCall {
                agent_id: "spawn-1".into(),
                call_id: format!("child{n}"),
                name: "Bash".into(),
                input: serde_json::json!({"command": format!("step {n}")}),
            })
            .await;
        }
        let painted = ui.frames_painted() - before;
        assert_eq!(
            painted, 1,
            "16 child tool calls must paint at most one budgeted frame, painted {painted}"
        );
        let agents = ui.agent_rows.lock().unwrap();
        assert_eq!(
            (*agents)[0].tools,
            16,
            "every child tool call must reach the row's count"
        );
        assert_eq!(
            agents[0].children.len(),
            2,
            "the tree keeps the newest two calls even when the paints are held"
        );
    }

    /// #472: a child that STARTS or FINISHES paints at once — it must never wait for a tick.
    ///
    /// The budget is for streams only. A lifecycle edge is a discrete state change the operator is
    /// watching for, so `AgentStarted`, `AgentSettled` and `AgentFinished` are deliberately NOT
    /// budgeted. This test proves it inside a budget interval a held delta has already consumed.
    #[tokio::test]
    async fn a_child_lifecycle_edge_paints_at_once_on_the_frame_budget() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.set_frame_budget(Some(Duration::from_secs(3600)));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;

        let before = ui.frames_painted();
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        assert!(
            ui.frames_painted() > before,
            "AgentStarted must paint at once, not wait for the tick"
        );
        assert!(
            painted(&ui).contains("map jack-core"),
            "the started child must be on the frame it painted: {:?}",
            painted(&ui)
        );

        // Spend the budget: the first delta paints, the second is held.
        ui.emit(UiEvent::AgentTextDelta {
            agent_id: "spawn-1".into(),
            text: "a".to_string(),
        })
        .await;
        ui.emit(UiEvent::AgentTextDelta {
            agent_id: "spawn-1".into(),
            text: "b".to_string(),
        })
        .await;
        assert!(
            ui.stream_frame_pending(),
            "the second delta is inside the budget and must have been held"
        );

        let before = ui.frames_painted();
        ui.emit(UiEvent::AgentSettled {
            agent_id: "spawn-1".into(),
        })
        .await;
        assert!(
            ui.frames_painted() > before,
            "AgentSettled must paint at once, not wait for the tick"
        );
        assert!(
            !ui.stream_frame_pending(),
            "the settle frame carries the held child delta, so nothing is still owed"
        );

        let before = ui.frames_painted();
        ui.emit(UiEvent::AgentFinished {
            agent_id: "spawn-1".into(),
            ok: true,
            detail: None,
        })
        .await;
        assert!(
            ui.frames_painted() > before,
            "AgentFinished must paint at once, not wait for the tick"
        );
        assert!(
            painted(&ui).contains('\u{2714}'),
            "the child's verdict must land on the frame: {:?}",
            painted(&ui)
        );
    }

    /// #472: a held child event owes a frame, and the driver's tick pays it.
    ///
    /// Same contract as #478 has for the lead: holding the paint is only safe if the state still
    /// reaches the terminal. `emit` applies every child event to the rows/transcripts, and `tick`
    /// flushes the frame it held — so a child's last tool count cannot be left unpainted after the
    /// child goes quiet.
    #[tokio::test]
    async fn a_held_child_event_owes_a_frame_that_the_tick_paints() {
        let ui = TuiUi::new(TestBackend::new(100, 30));
        ui.set_frame_budget(Some(Duration::from_secs(3600)));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AgentStarted {
            agent_id: "spawn-1".into(),
            kind: "Explore".into(),
            label: "map jack-core".into(),
        })
        .await;
        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child1".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "step 1"}),
        })
        .await;
        assert!(
            !ui.stream_frame_pending(),
            "the first child event is outside the budget and must have painted"
        );

        ui.emit(UiEvent::AgentToolCall {
            agent_id: "spawn-1".into(),
            call_id: "child2".into(),
            name: "Bash".into(),
            input: serde_json::json!({"command": "step 2"}),
        })
        .await;
        assert!(
            ui.stream_frame_pending(),
            "a child event inside the frame budget must owe a frame instead of painting one"
        );
        assert!(
            !painted(&ui).contains("2 tools"),
            "a held child event must not have painted, or the budget is not being applied: {:?}",
            painted(&ui)
        );
        assert_eq!(
            (*ui.agent_rows.lock().unwrap())[0].tools,
            2,
            "the held child event must still have reached the state"
        );

        ui.tick();
        assert!(
            !ui.stream_frame_pending(),
            "the tick must pay the owed frame"
        );
        assert!(
            painted(&ui).contains("2 tools"),
            "the tick did not paint the held child update, so the panel lags its own state: {:?}",
            painted(&ui)
        );
    }

    /// #472: with NO budget installed every child event paints — the #478 property, kept.
    ///
    /// The `TestBackend` tests above observe each child event through the state, but several also
    /// read the frame per event. A `TestBackend` has no budget, so nothing may be coalesced.
    #[tokio::test]
    async fn without_a_frame_budget_every_child_event_paints() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        let before = ui.frames_painted();
        for i in 0..4 {
            ui.emit(UiEvent::AgentTextDelta {
                agent_id: "spawn-1".into(),
                text: format!("{i}"),
            })
            .await;
        }
        assert_eq!(
            ui.frames_painted() - before,
            4,
            "no budget means no coalescing"
        );
    }

    /// #295 gap 4: a session that never writes a task list must render EXACTLY what it rendered
    /// before this feature — no panel, and no `ctrl+t` in the footer (the dead-key ban, #145).
    ///
    /// This is the guard that keeps the change invisible to every session that does not use
    /// `TodoWrite`, which is most of them.
    #[tokio::test]
    async fn a_session_with_no_task_list_draws_no_key_and_no_panel() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        assert_eq!(ui.task_count(), 0, "a fresh session has no task list");
        let text = frame(&ui);
        // The exact hint I append, not a loose `tasks` match: `tool_render` draws `(no tasks)`
        // inside a call body, so a substring test would pass or fail for the wrong reason.
        assert!(
            !text.contains("^T tasks"),
            "the footer must not advertise a task list that does not exist (#295 gap 4):\n{text}"
        );
        assert!(
            !text.contains("task list"),
            "no panel may be drawn for an empty list:\n{text}"
        );
        // The toggle is a no-op, not an empty panel — the key must never open a bare box.
        ui.toggle_task_list();
        assert!(!ui.task_list_open(), "ctrl+t opened an empty task list");
        let text = frame(&ui);
        assert!(
            !text.contains("task list"),
            "ctrl+t painted a panel with nothing in it (#295 gap 4):\n{text}"
        );
    }

    /// #295 gap 4: a `TodoWrite` call replaces the live list, and `ctrl+t` draws it — the three
    /// statuses keep distinct marks, so `in progress` reads differently from `pending`.
    #[tokio::test]
    async fn a_todo_write_call_fills_the_task_list_and_ctrl_t_draws_it() {
        // A WIDE frame on purpose: the default hint line is already exactly 80 columns, so at
        // width 80 the appended `· ^T tasks` would be clipped and the hint assertion would fail
        // for a reason that has nothing to do with the hint being drawn.
        let ui = TuiUi::new(TestBackend::new(120, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "todo1".into(),
            name: "TodoWrite".into(),
            input: serde_json::json!({
                "todos": [
                    {"content": "TASK_ALPHA_DONE", "status": "completed", "activeForm": "a"},
                    {"content": "TASK_BETA_NOW", "status": "in_progress", "activeForm": "b"},
                    {"content": "TASK_GAMMA_NEXT", "status": "pending", "activeForm": "c"},
                ]
            }),
        })
        .await;
        assert_eq!(ui.task_count(), 3, "the three todos were not captured");
        // Closed by default: the list lives behind the key, not over the conversation.
        let text = frame(&ui);
        assert!(
            !text.contains("TASK_ALPHA_DONE"),
            "the list must not draw itself without ctrl+t:\n{text}"
        );
        // The footer hint is the IDLE row's (the working row has no hint line at all), so settle
        // the turn before reading it.
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;
        let text = frame(&ui);
        // The footer now names the key, because there IS a list to open.
        assert!(
            text.contains("^T tasks"),
            "the footer did not name the task-list key once a list exists:\n{text}"
        );

        ui.toggle_task_list();
        assert!(ui.task_list_open(), "ctrl+t did not open the task list");
        let text = frame(&ui);
        for marker in ["TASK_ALPHA_DONE", "TASK_BETA_NOW", "TASK_GAMMA_NEXT"] {
            assert!(
                text.contains(marker),
                "the open task list is missing {marker} (#295 gap 4):\n{text}"
            );
        }
        // The three statuses carry three DIFFERENT marks — otherwise the list is a bag of words
        // and cannot answer "what is still open?".
        assert!(
            text.contains("\u{2714} TASK_ALPHA_DONE"),
            "a completed task must carry its own mark:\n{text}"
        );
        assert!(
            text.contains("\u{25fc} TASK_BETA_NOW"),
            "an in-progress task must carry its own mark:\n{text}"
        );
        assert!(
            text.contains("\u{25fb} TASK_GAMMA_NEXT"),
            "a pending task must carry its own mark:\n{text}"
        );

        // And the same key closes it, returning the frame to the conversation.
        ui.toggle_task_list();
        assert!(!ui.task_list_open(), "ctrl+t did not close the task list");
        let text = frame(&ui);
        assert!(
            !text.contains("TASK_ALPHA_DONE"),
            "the closed list is still on screen:\n{text}"
        );
    }

    /// T-50: the panel's close key comes from the LIVE table, like the `tasks` chip in the footer
    /// and the background panel beside it. A rebound `toggle-task-list` is named under its new
    /// key, and an unbound one drops the hint rather than advertising a key that cannot close
    /// anything.
    #[tokio::test]
    async fn the_task_panel_close_hint_follows_the_live_binding() {
        let ui = TuiUi::new(TestBackend::new(120, 24));
        let mut rebound = crate::keymap::Keymap::defaults();
        rebound.bind_composer(
            ComposerKey::ToggleTaskList,
            Key::parse("ctrl+n").expect("ctrl+n"),
        );
        ui.set_keymap(rebound);
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "todo1".into(),
            name: "TodoWrite".into(),
            input: serde_json::json!({
                "todos": [
                    {"content": "PANEL_ALPHA", "status": "in_progress", "activeForm": "a"}
                ]
            }),
        })
        .await;
        ui.toggle_task_list();
        assert!(ui.task_list_open(), "the task panel did not open");
        let text = frame(&ui);
        assert!(
            text.contains("\u{b7} ^N to close"),
            "the panel must name the LIVE binding, not a hard-coded ctrl+t (T-50):\n{text}"
        );
        assert!(
            !text.contains("ctrl+t"),
            "the old key must not be advertised after a rebind:\n{text}"
        );

        // Unbound: no close hint at all, rather than a key that does nothing.
        let mut unbound = crate::keymap::Keymap::defaults();
        unbound.unbind_composer(ComposerKey::ToggleTaskList);
        ui.set_keymap(unbound);
        let text = frame(&ui);
        assert!(
            !text.contains("to close"),
            "an unbound close key must drop the hint, not name a dead key (T-50):\n{text}"
        );
    }

    /// #295 gap 2b: the background panel's own close hint follows the LIVE binding, the same T-50
    /// discipline the task panel just above is graded by.
    ///
    /// The title derives its key from the table at draw time (`tui.rs:4425-4435`), but until now
    /// only the FOOTER chip was graded for a rebind (`the_background_hint_follows_a_rebound_key`).
    /// Those are different draws: the footer is suppressed at zero and lives in the idle arm, while
    /// the title is painted only while the panel owns the frame — so a hard-coded `ctrl+b` in the
    /// title would have passed every existing test.
    #[tokio::test]
    async fn the_background_panel_close_hint_follows_the_live_binding() {
        let ui = TuiUi::new(TestBackend::new(120, 24));
        let mut rebound = crate::keymap::Keymap::defaults();
        rebound.bind_composer(
            ComposerKey::ToggleBackgroundTasks,
            Key::parse("ctrl+n").expect("ctrl+n"),
        );
        ui.set_keymap(rebound);
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![bg_row("bg1", "BG_ROW_REBIND", "idle")],
        })
        .await;
        ui.toggle_background_tasks();
        assert!(
            ui.background_list_open(),
            "the background panel did not open"
        );
        let text = frame(&ui);
        assert!(
            text.contains("\u{b7} ^N to close"),
            "the panel must name the LIVE binding, not a hard-coded ctrl+b (T-50):\n{text}"
        );
        assert!(
            !text.contains("^B to close"),
            "the old key must not be advertised after a rebind:\n{text}"
        );

        // Unbound: no close hint at all, rather than a key that does nothing.
        let mut unbound = crate::keymap::Keymap::defaults();
        unbound.unbind_composer(ComposerKey::ToggleBackgroundTasks);
        ui.set_keymap(unbound);
        let text = frame(&ui);
        assert!(
            !text.contains("to close"),
            "an unbound close key must drop the hint, not name a dead key (T-50):\n{text}"
        );
    }

    /// #295 gap 4: a LATER `TodoWrite` replaces the list rather than appending to it, and a
    /// malformed call (no `todos` array) leaves the list alone instead of erasing what the
    /// operator is reading.
    #[tokio::test]
    async fn a_second_todo_write_replaces_the_list_and_a_bad_one_keeps_it() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        let write = |call_id: &'static str, input: serde_json::Value| UiEvent::ToolCallRequested {
            turn: 1,
            call_id: call_id.into(),
            name: "TodoWrite".into(),
            input,
        };
        ui.emit(write(
            "t1",
            serde_json::json!({"todos": [
                {"content": "OLD_ONE", "status": "pending", "activeForm": "o"},
                {"content": "OLD_TWO", "status": "pending", "activeForm": "o"},
            ]}),
        ))
        .await;
        assert_eq!(ui.task_count(), 2, "the first list was not captured");

        // A malformed call must not erase a list the operator may be looking at.
        ui.emit(write("t2", serde_json::json!({"note": "no todos here"})))
            .await;
        assert_eq!(
            ui.task_count(),
            2,
            "a TodoWrite with no `todos` array erased the live list"
        );

        // A well-formed one REPLACES it — the checklist is the model's current state, not a log.
        ui.emit(write(
            "t3",
            serde_json::json!({"todos": [
                {"content": "NEW_ONLY", "status": "in_progress", "activeForm": "n"},
            ]}),
        ))
        .await;
        assert_eq!(
            ui.task_count(),
            1,
            "the second list did not replace the first"
        );
        ui.toggle_task_list();
        let text = frame(&ui);
        assert!(
            text.contains("NEW_ONLY"),
            "the replacement item is missing:\n{text}"
        );
        for stale in ["OLD_ONE", "OLD_TWO"] {
            assert!(
                !text.contains(stale),
                "the previous list's {stale} survived the replacement (#295 gap 4):\n{text}"
            );
        }
    }

    /// #295 gap 4: the panel owns the whole frame, so nothing from the conversation shows through
    /// it — the same posture the card pager takes. Without this a task list would be a translucent
    /// overlay drawn over rows the operator is reading.
    #[tokio::test]
    async fn the_task_list_panel_replaces_the_frame_instead_of_overlaying_it() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "CHAT_ROW_UNDER_THE_PANEL".into(),
        })
        .await;
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;
        assert!(
            frame(&ui).contains("CHAT_ROW_UNDER_THE_PANEL"),
            "precondition: the chat row must be on screen before the panel opens"
        );

        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "todo2".into(),
            name: "TodoWrite".into(),
            input: serde_json::json!({"todos": [
                {"content": "PANEL_ITEM", "status": "pending", "activeForm": "p"},
            ]}),
        })
        .await;
        ui.toggle_task_list();
        let text = frame(&ui);
        assert!(
            text.contains("PANEL_ITEM"),
            "the panel did not draw its item:\n{text}"
        );
        assert!(
            !text.contains("CHAT_ROW_UNDER_THE_PANEL"),
            "the task list must own the frame, not overlay the chat (#295 gap 4):\n{text}"
        );
    }

    /// One live detached child, as the runner's `on_change` callback would map it.
    fn bg_row(id: &str, label: &str, activity: &str) -> crate::BackgroundTaskRow {
        crate::BackgroundTaskRow {
            id: id.into(),
            label: label.into(),
            agent_type: Some("general-purpose".into()),
            activity: activity.into(),
            status: "running".into(),
            // #617: a child row, which is what this helper has always built — the monitor variant
            // is `monitor_row` below.
            kind: crate::KIND_CHILD.into(),
            elapsed_secs: Some(12),
            output_path: None,
        }
    }

    /// #617: one armed `Monitor` watch, as the relay's `on_change` callback maps it — the same
    /// shape the panel draws, with the label being the `description` the operator armed it with.
    fn monitor_row(id: &str, label: &str, age_secs: u64) -> crate::BackgroundTaskRow {
        crate::BackgroundTaskRow {
            id: id.into(),
            label: label.into(),
            agent_type: None,
            activity: "sleep 300".into(),
            status: "running".into(),
            kind: crate::KIND_MONITOR.into(),
            elapsed_secs: Some(age_secs),
            output_path: Some(std::path::PathBuf::from("/tmp/m.log")),
        }
    }

    /// #772 §2: a row of any kind, optionally carrying a REAL output file — the shape the open
    /// path reads to decide between the agent transcript and a tail.
    fn tail_row(
        id: &str,
        label: &str,
        kind: &str,
        path: Option<std::path::PathBuf>,
    ) -> crate::BackgroundTaskRow {
        crate::BackgroundTaskRow {
            id: id.into(),
            label: label.into(),
            agent_type: None,
            activity: "cargo test".into(),
            status: "running".into(),
            kind: kind.into(),
            elapsed_secs: Some(4),
            output_path: path,
        }
    }

    /// #772 §2: write a real output file under the temp dir and hand back its path, so a tail test
    /// reads bytes a child would have written rather than a `Vec` the pane was handed.
    fn tmp_output(tag: &str, body: &[u8]) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-tui-772-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{tag}.log"));
        std::fs::write(&path, body).unwrap();
        path
    }

    /// #295 gap 2b: the count on the status row now has a list behind it — `ctrl+b` opens the live
    /// detached children full-frame, and a session with nothing detached draws no key and no panel.
    ///
    /// All four halves are load-bearing:
    /// (i) silence at zero — no hint, no panel, and the key is a no-op, because an empty panel is
    ///     the dead-key class the status row bans (#145/T-50) and an ordinary session's frame must
    ///     stay byte-identical;
    /// (ii) the panel names the live children (label, activity, state, age), so the operator can
    ///     see WHAT the number counted, not only how many;
    /// (iii) it replaces the frame rather than overlaying a chat row the operator is reading;
    /// (iv) a session that never had a background child draws no key at all — the gap-2 footer is
    ///     unchanged.
    #[tokio::test]
    async fn the_background_task_list_names_what_the_count_counts() {
        let ui = TuiUi::new(TestBackend::new(120, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::AssistantTextDelta {
            turn: 1,
            text: "CHAT_ROW_BEHIND_THE_BG_PANEL".into(),
        })
        .await;
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;
        assert!(
            frame(&ui).contains("CHAT_ROW_BEHIND_THE_BG_PANEL"),
            "precondition: the chat row must be on screen first"
        );

        // (i) silence at zero: no hint, no panel, and the key must be a no-op.
        assert_eq!(
            ui.background_task_count(),
            0,
            "a fresh session has no detached children"
        );
        let none = frame(&ui);
        assert!(
            !none.contains("^B bg"),
            "the footer must not advertise a list with nothing in it (#295 gap 2b):\n{none}"
        );
        assert!(
            !none.contains("background tasks"),
            "no panel may be drawn at zero (#295 gap 2b):\n{none}"
        );
        ui.toggle_background_tasks();
        assert!(
            !ui.background_list_open(),
            "ctrl+b opened an empty background-task list"
        );
        assert!(
            !frame(&ui).contains("background tasks"),
            "ctrl+b painted a panel with nothing in it (#295 gap 2b)"
        );

        // Two live detached children land on the SAME event as the count.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 2,
            rows: vec![
                bg_row("bg1", "BG_ROW_WATCH", "Read crates/jack-core/src/tasks.rs"),
                bg_row("bg2", "BG_ROW_AUDIT", "Bash cargo metadata"),
            ],
        })
        .await;
        assert_eq!(ui.background_task_count(), 2, "the rows were not stored");
        // (iv)/(ii): the footer names the key now that there IS a list, sourced from the table.
        let hinted = frame(&ui);
        assert!(
            hinted.contains("^B bg"),
            "the footer did not name the background-task key once rows exist:\n{hinted}"
        );
        assert!(
            !hinted.contains("BG_ROW_WATCH"),
            "the list must not draw itself without ctrl+b:\n{hinted}"
        );

        ui.toggle_background_tasks();
        assert!(ui.background_list_open(), "ctrl+b did not open the list");
        let text = frame(&ui);
        // (ii) the panel names the live children — the identity, not just the figure.
        for marker in [
            "BG_ROW_WATCH",
            "BG_ROW_AUDIT",
            "Read crates/jack-core/src/tasks.rs",
            "2",
        ] {
            assert!(
                text.contains(marker),
                "the open background list is missing {marker} (#295 gap 2b):\n{text}"
            );
        }
        // (iii) replace, not overlay: the chat row is gone while the panel is up.
        assert!(
            !text.contains("CHAT_ROW_BEHIND_THE_BG_PANEL"),
            "the background list must own the frame, not overlay the chat (#295 gap 2b):\n{text}"
        );

        // A child finishing updates the list; the last one clears it and closes the panel rather
        // than leaving a view of nothing on screen.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![bg_row("bg2", "BG_ROW_AUDIT", "Bash cargo metadata")],
        })
        .await;
        let one = frame(&ui);
        assert!(
            one.contains("BG_ROW_AUDIT"),
            "the remaining child must still be listed:\n{one}"
        );
        assert!(
            !one.contains("BG_ROW_WATCH"),
            "a finished child must leave the list:\n{one}"
        );
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 0,
            rows: Vec::new(),
        })
        .await;
        assert!(
            !ui.background_list_open(),
            "the panel must close when the last child finishes"
        );
        let cleared = frame(&ui);
        assert!(
            !cleared.contains("BG_ROW_AUDIT"),
            "the list must be empty once nothing is detached:\n{cleared}"
        );
        assert!(
            !cleared.contains("^B bg"),
            "the footer must stop advertising the key at zero:\n{cleared}"
        );
        assert!(
            cleared.contains("CHAT_ROW_BEHIND_THE_BG_PANEL"),
            "closing the panel must return the frame to the conversation:\n{cleared}"
        );

        // Witness for the CI trace (libtest hides prints for a PASSING test).
        witness(&format!(
            "WITNESS #295-gap2b: open_panel={:?}",
            text.lines()
                .find(|line| line.contains("background tasks"))
                .unwrap_or("")
        ));
    }

    /// #617: a `Monitor` watch is a ROW of the background surface, not a second panel.
    ///
    /// The surface is where an operator already looks for background work (`ctrl+b`, the one #295
    /// gap 2b built), so a watch belongs on it beside the detached children rather than on a view of
    /// its own — and the renderer needs no per-kind branch to draw one: a watch row carries the same
    /// fields, `label` being the `description` the operator armed and `activity` the command line.
    /// That is what this pins at the renderer seam, with both kinds in one push so the mix is the
    /// case under test rather than two separate ones.
    ///
    /// The second half is the CURSOR: `ctrl+x` stops the row the panel marks, so a push that
    /// shrinks the list must bring the mark back inside the live set. A watch that exits under an
    /// open panel previously left the index past the end, and the stop key would then have aimed at
    /// a row that no longer existed.
    #[tokio::test]
    async fn a_monitor_watch_is_a_row_of_the_background_surface() {
        let ui = TuiUi::new(TestBackend::new(120, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;
        ui.emit(UiEvent::MonitorsChanged {
            count: 1,
            rows: vec![monitor_row("mon1", "BG_MONITOR_WATCH_617", 42)],
        })
        .await;
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![bg_row("bg1", "BG_CHILD_ROW_617", "sleep 300")],
        })
        .await;
        ui.toggle_background_tasks();
        assert!(
            ui.background_list_open(),
            "the panel must open when a watch is armed, exactly as it does for a child"
        );
        let text = frame(&ui);
        for marker in ["BG_MONITOR_WATCH_617", "BG_CHILD_ROW_617", "sleep 300"] {
            assert!(
                text.contains(marker),
                "the background surface does not list {marker} (#617) — a watch is a row of this \
                 panel, not a view of its own:\n{text}"
            );
        }
        // The panel names its own stop key, derived from the table (T-50).
        assert!(
            text.contains("\u{b7} ^X to stop"),
            "the panel must advertise the stop key it owns (#617):\n{text}"
        );

        // The cursor follows a shrinking list: with two rows the mark can sit on the second, and a
        // push down to one has to pull it back rather than leave it aimed past the end. The panel
        // orders detached children first and watches after (`background_panel_rows`), so the second
        // row is the watch.
        ui.background_move_selection(1);
        assert_eq!(
            ui.background_selected_row().map(|row| row.id),
            Some("mon1".to_string()),
            "the cursor did not move to the second row"
        );
        ui.emit(UiEvent::MonitorsChanged {
            count: 0,
            rows: Vec::new(),
        })
        .await;
        let shrunk = frame(&ui);
        assert!(
            ui.background_list_open(),
            "one live child remains, so the panel must stay open — closing on the monitors' count \
             alone would hide a row that is still running (#617):\n{shrunk}"
        );
        assert!(
            ui.background_selected_row().is_some(),
            "an open panel always marks a row: a cursor left past the end would make `ctrl+x` \
             address nothing (#617)"
        );
        assert!(
            shrunk.contains("BG_CHILD_ROW_617"),
            "the surviving child must still be listed after the watch ended:\n{shrunk}"
        );
        assert!(
            !shrunk.contains("BG_MONITOR_WATCH_617"),
            "the ended watch must leave the panel:\n{shrunk}"
        );
    }

    /// #295 U4: a live chip must survive a terminal as wide as the bare hint line itself.
    ///
    /// `composer_hints()` is exactly 80 columns at the default bindings, and the chips that name
    /// the task-list and background-task keys were appended after it. The status row is drawn with
    /// no wrap, so on an 80-column terminal ratatui truncated those chips away: the keys worked but
    /// nothing advertised them — the dead-key class (#145/T-50) the chips exist to prevent. This
    /// asserts the chip is still named at 80, and that what gives way says so with `…` rather than
    /// silently disappearing.
    #[tokio::test]
    async fn a_live_footer_chip_survives_an_eighty_column_row() {
        let ui = TuiUi::new(TestBackend::new(80, 24));
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::ToolCallRequested {
            turn: 1,
            call_id: "todo1".into(),
            name: "TodoWrite".into(),
            input: serde_json::json!({
                "todos": [
                    {"content": "TASK_ALPHA_DONE", "status": "completed", "activeForm": "a"},
                ]
            }),
        })
        .await;
        assert_eq!(ui.task_count(), 1, "the todo was not captured");
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;

        let text = frame(&ui);
        assert!(
            text.contains("^T tasks"),
            "an 80-column footer must still name the task-list key (#295 U4):\n{text}"
        );
        assert!(
            text.contains('\u{2026}'),
            "the shortened hints must admit they were shortened:\n{text}"
        );
        // The chip must be the row's LAST content, not something the truncator clipped mid-way:
        // `buffer_text` pads every row to the frame width, so a raw length check is vacuous.
        let footer = text
            .lines()
            .find(|line| line.contains("^T tasks"))
            .unwrap_or_else(|| panic!("no footer row names the key:\n{text}"));
        assert!(
            footer.trim_end().ends_with("tasks"),
            "the chip was clipped instead of fitted:\n{footer:?}"
        );
    }

    /// The fitter cuts at a ` · ` boundary, so every hint it keeps is a whole hint: a half-written
    /// `^C canc` advertises nothing, which is the dead-key defect one step further in.
    #[test]
    fn fitting_the_footer_keeps_each_hint_whole() {
        let base = "\u{2191}\u{2193} scroll \u{b7} / cmds \u{b7} \u{21e5} complete";
        // Everything fits untouched.
        assert_eq!(fit_hints(base, 100), base);
        // A narrow budget drops whole hints and marks the cut.
        let cut = fit_hints(base, 20);
        assert!(
            cut.ends_with('\u{2026}'),
            "a shortened line ends in `…`: {cut:?}"
        );
        assert!(
            !cut.contains("comple"),
            "no hint may be cut mid-word: {cut:?}"
        );
        for part in cut.trim_end_matches('\u{2026}').split(" \u{b7} ") {
            assert!(
                base.split(" \u{b7} ").any(|h| h == part),
                "`{part}` is not a whole hint: {cut:?}"
            );
        }
        // Too narrow for even the first hint: a hard cut, never an empty row (which would read as
        // "this terminal has no keys at all").
        let tiny = fit_hints(base, 4);
        assert!(!tiny.is_empty(), "a 4-cell footer must not go blank");
        assert!(tiny.chars().count() <= 4, "{tiny:?} overflows 4 cells");
    }

    /// #813: the exit hint is not optional copy. It sat last, so every live chip cut exactly the
    /// one key that gets the operator out of a session — a row with monitors armed advertised the
    /// monitors and lost `^D exit`. It is reserved first and survives a row too narrow for anything
    /// else, and the chips still all make it (they are the reason the base yielded).
    #[test]
    fn fitting_the_footer_never_loses_the_exit_hint() {
        let base = "\u{2191}\u{2193} scroll \u{b7} / cmds \u{b7} \u{21e5} complete \u{b7} \
                    ^C cancel \u{b7} ^D exit";
        let live = vec!["^T tasks".to_string()];
        let fitted = fit_footer(base, &live, 70);
        assert!(
            fitted.contains("^D exit"),
            "a 70-column row with a live chip must still name the exit key: {fitted:?}"
        );
        assert!(
            fitted.contains("^T tasks"),
            "the chip the row exists for is still there: {fitted:?}"
        );
        assert!(
            fitted.chars().count() <= 70,
            "the row still fits its width: {fitted:?}"
        );
        // Narrower than the exit hint plus the chip: the exit hint alone still stands.
        let tiny = fit_footer(base, &live, 30);
        assert!(
            tiny.contains("^D exit"),
            "the exit hint outlives everything else: {tiny:?}"
        );
        // With nothing live the base is returned untouched, so pinned frames are unchanged.
        assert_eq!(fit_footer(base, &[], 70), base);
        // A rebound exit key is reserved under its new name, not a hard-coded `^D`.
        let rebound = "/ cmds \u{b7} ^X exit";
        let fitted = fit_footer(rebound, &live, 40);
        assert!(
            fitted.contains("^X exit"),
            "the reservation follows the live binding: {fitted:?}"
        );
    }

    /// The exit hint is found by its trailing word, so a line that ends in some other hint is
    /// returned whole and reserved nothing.
    #[test]
    fn the_exit_hint_is_split_off_by_its_trailing_word() {
        assert_eq!(split_exit_hint("a \u{b7} ^D exit"), ("a", Some("^D exit")));
        assert_eq!(split_exit_hint("^D exit"), ("", Some("^D exit")));
        assert_eq!(split_exit_hint("a \u{b7} b"), ("a \u{b7} b", None));
        assert_eq!(split_exit_hint("a exit b"), ("a exit b", None));
    }

    /// #295 gap 2b: the key is advertised from the LIVE table, so a rebound action is named under
    /// its new key and an unbound one drops the hint — the T-50 rule the task list already follows.
    #[tokio::test]
    async fn the_background_hint_follows_a_rebound_key() {
        let ui = TuiUi::new(TestBackend::new(120, 24));
        let mut rebound = crate::keymap::Keymap::defaults();
        rebound.bind_composer(
            ComposerKey::ToggleBackgroundTasks,
            Key::parse("ctrl+n").expect("ctrl+n"),
        );
        ui.set_keymap(rebound);
        ui.emit(UiEvent::TurnStarted { turn: 1 }).await;
        ui.emit(UiEvent::TurnSettled { turn: 1 }).await;
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![bg_row("bg1", "BG_ROW_REBOUND", "idle")],
        })
        .await;
        let text = frame(&ui);
        assert!(
            text.contains("^N bg"),
            "the hint must name the LIVE binding, not a hard-coded ^B (T-50):\n{text}"
        );
        assert!(
            !text.contains("^B bg"),
            "the old key must not be advertised after a rebind:\n{text}"
        );
    }

    /// #507 acceptance 1: `/model` opens a PICKER — a list of selectable rows over the current
    /// model, not a free-text prompt. Up/Down move the cursor and Enter resolves the row.
    #[test]
    fn the_model_picker_opens_over_the_choices_and_resolves_a_row() {
        let ui = TuiUi::new(TestBackend::new(120, 24));
        assert!(!ui.modal_is_model(), "no picker before /model");
        ui.render_model("model-a", &["model-a".into(), "model-b".into()]);
        assert!(ui.modal_is_model(), "/model must open the picker");
        let text = frame(&ui);
        assert!(text.contains("model: model-a"), "current model: {text}");
        assert!(text.contains("model-b"), "the choices are listed: {text}");
        // Down moves the cursor to the second row; Enter resolves it to a 0-based index.
        ui.model_move(1);
        assert_eq!(
            ui.apply_model_key(Key::ENTER),
            Some(crate::ModelChoice::Chosen { index: 1 })
        );
        assert!(!ui.modal_is_model(), "a resolved picker closes");
    }

    /// #507 acceptance 3: Esc cancels and selects nothing.
    #[test]
    fn cancelling_the_model_picker_chooses_nothing() {
        let ui = TuiUi::new(TestBackend::new(120, 24));
        ui.render_model("model-a", &["model-a".into(), "model-b".into()]);
        assert_eq!(
            ui.apply_model_key(Key::ESC),
            Some(crate::ModelChoice::Cancel)
        );
        assert!(!ui.modal_is_model());
    }

    /// #507 acceptance 4: the status line follows the switch. Only the header's model segment is
    /// rewritten; the cwd and branch the runner captured at launch stay byte-identical.
    #[test]
    fn the_status_line_reflects_a_model_switch() {
        let ui = TuiUi::new(TestBackend::new(120, 12));
        ui.set_header("jack \u{b7} old-model \u{b7} ~/w \u{b7} main");
        ui.set_model("new-model");
        let text = frame(&ui);
        assert!(
            text.contains("new-model"),
            "the new model is on the row: {text}"
        );
        assert!(!text.contains("old-model"), "the old model is gone: {text}");
        assert!(text.contains("~/w"), "cwd survives the switch: {text}");
        assert!(text.contains("main"), "branch survives the switch: {text}");
    }

    /// #295/U6: the expanded run's own view folds a long single-line result under the call, and
    /// the `ctrl+o` full view still carries it whole.
    ///
    /// The defect the issue names is a raw JSON result wrapping at column 0 in the transcript,
    /// where it reads as another answer line. `tool_render::visual_rows` implements the fold, but
    /// before this the only caller was its own unit test — no view drew it, so the U6 claim was
    /// false evidence. This pins the fold at the *view* that draws a successful body (`run_inline`)
    /// and pins the counter-promise that `run_full` is never capped: folding the stored rows would
    /// truncate the one view that exists to show everything.
    #[test]
    fn an_expanded_run_folds_a_long_result_row_but_the_full_view_keeps_it() {
        let theme = Theme::dark();
        let json = format!("{{\"k\":\"{}\"}}", "x".repeat(500));
        let long = format!("{}{json}", tool_render::TOOL_RESULT);
        let body = vec![Line::from(Span::styled(
            long.clone(),
            tone_style(Tone::Plain, &theme),
        ))];
        let member = ToolMember {
            header: Line::from("Grep  \u{2714} ok 0.1s"),
            body,
            error_preview: Vec::new(),
            remainder: None,
            name: "Grep".to_string(),
            failed: false,
            elapsed: Duration::from_millis(100),
            pre: Vec::new(),
        };
        fn text(line: &Line<'static>) -> String {
            line.spans.iter().map(|s| s.content.to_string()).collect()
        }

        let inline: Vec<String> = run_inline(std::slice::from_ref(&member), &theme)
            .iter()
            .map(text)
            .collect();
        let hangs = inline
            .iter()
            .any(|r| r.starts_with(tool_render::TOOL_RESULT_CONT));
        assert!(hangs, "a fold must hang under the call: {inline:?}");
        let names_cut = inline
            .iter()
            .any(|r| r.contains("\u{2026} +") && r.contains(" chars"));
        assert!(names_cut, "the truncated remainder is named: {inline:?}");
        let stripe = inline.iter().any(|r| r == &long);
        assert!(!stripe, "the unfolded stripe must not be drawn: {inline:?}");

        // The counter-promise: every result row, whole.
        let full: Vec<String> = run_full(&[member], &theme).iter().map(text).collect();
        let whole = full.iter().any(|r| r == &long);
        assert!(whole, "the ctrl+o view is never capped: {full:?}");
    }

    /// #295: an expanded run past [`INLINE_CAP`] names what it still hides, ONCE, and never brings
    /// back the per-row expand key #358 moved to the footer.
    ///
    /// This is the remainder row `tool_render::card_hint`'s doc used to claim it produced.
    /// `card_hint` has no production caller — only its own unit test — and the row is emitted here,
    /// without a key. The pin keeps doc and renderer from drifting apart again, and it covers a cap
    /// branch no other test drove: nothing else builds a run longer than [`INLINE_CAP`].
    #[test]
    fn an_expanded_run_names_what_its_cap_hides_without_repeating_the_key() {
        let theme = Theme::dark();
        let mut body: Vec<Line<'static>> = Vec::new();
        for i in 0..20 {
            let tone = tone_style(Tone::Plain, &theme);
            body.push(Line::from(Span::styled(format!("line {i}"), tone)));
        }
        let member = ToolMember {
            header: Line::from("Grep  \u{2714} ok 0.1s"),
            body,
            error_preview: Vec::new(),
            remainder: None,
            name: "Grep".to_string(),
            failed: false,
            elapsed: Duration::from_millis(100),
            pre: Vec::new(),
        };
        fn text(line: &Line<'static>) -> String {
            line.spans.iter().map(|s| s.content.to_string()).collect()
        }

        let inline: Vec<String> = run_inline(std::slice::from_ref(&member), &theme)
            .iter()
            .map(text)
            .collect();
        let kept = inline.iter().filter(|r| r.starts_with("line ")).count();
        assert_eq!(
            kept, INLINE_CAP,
            "the cap draws exactly INLINE_CAP result rows: {inline:?}"
        );
        let remainder = inline
            .iter()
            .find(|r| r.contains('\u{2026}'))
            .unwrap_or_else(|| panic!("a capped run must name its remainder: {inline:?}"));
        assert_eq!(
            remainder,
            &format!("  \u{2026} +{} lines", 20 - INLINE_CAP),
            "the remainder counts exactly what the cap hid: {inline:?}"
        );
        assert!(
            !remainder.contains("to expand"),
            "the expand key is advertised once, in the footer, never per row (#358): {inline:?}"
        );

        // The counter-promise, as in the U6 test above: the `ctrl+o` view is never capped.
        let full: Vec<String> = run_full(&[member], &theme).iter().map(text).collect();
        assert_eq!(
            full.iter().filter(|r| r.starts_with("line ")).count(),
            20,
            "the ctrl+o view is never capped: {full:?}"
        );
    }

    /// #758: the display clock renders in the operator's LOCAL zone by default, so a stamp stops
    /// disagreeing with `date(1)` in the same window. The arithmetic is pure -- the offset is
    /// injected -- so this proves the SHIFT, not the host's zone database.
    #[test]
    fn the_display_clock_shifts_into_the_local_zone_and_suffixes_utc_only() {
        // 2026-12-03T06:00:00Z (verified against Python's datetime, not by hand).
        let secs = 1_796_277_600u64;
        assert_eq!(clock_at(secs, ClockZone::Utc, |_| Some(7_200)), "06:00:00Z");
        assert_eq!(
            clock_at(secs, ClockZone::Local, |_| Some(7_200)),
            "08:00:00",
            "local time carries NO `Z`: it is not UTC, and the suffix is what said it was"
        );
        // A westward offset moves the hour back, not forward.
        assert_eq!(
            clock_at(secs, ClockZone::Local, |_| Some(-7_200)),
            "04:00:00"
        );
        // 00:30 UTC at UTC-5 is 19:30 the PREVIOUS day -- `rem_euclid` keeps it legal.
        assert_eq!(
            clock_at(1_800, ClockZone::Local, |_| Some(-18_000)),
            "19:30:00"
        );
        // An unreadable zone database degrades to UTC rather than drawing a blank clock.
        assert_eq!(clock_at(secs, ClockZone::Local, |_| None), "06:00:00");
        // An EMPTY pin means "not pinned", not "pin to nothing": a gate that must see the live
        // clock disarms an inherited pin with `JACK_TUI_CLOCK=`, and a blank header would be a
        // worse failure than the leak it was avoiding.
        //
        // Shape, not value: this reads the REAL clock, so asserting a particular string would be
        // a test that passes at one instant a day. The claim is that an empty pin falls through to
        // a well-formed stamp instead of returning the empty string.
        for blank in ["", "   ", "\t"] {
            let got = header_clock(Some(blank), ClockZone::Utc);
            assert_ne!(
                got, blank,
                "an empty pin was returned verbatim, blanking every header in the grid"
            );
            assert_eq!(
                got.len(),
                9,
                "an empty pin must still yield HH:MM:SSZ, got {got:?}"
            );
            assert!(
                got.ends_with('Z'),
                "the UTC arm keeps its suffix, got {got:?}"
            );
        }
    }

    /// #758: `ui.clock` / `JACK_TUI_CLOCK_ZONE` select the zone, and LOCAL is the default.
    #[test]
    fn the_clock_zone_defaults_to_local_and_accepts_utc() {
        assert_eq!(ClockZone::default(), ClockZone::Local);
        // Unset and unrecognised both land on local: local is the documented default, and a typo
        // must not silently hand back the UTC behaviour the operator was trying to leave.
        assert_eq!(ClockZone::from_vars(None), ClockZone::Local);
        assert_eq!(ClockZone::from_vars(Some(String::new())), ClockZone::Local);
        assert_eq!(
            ClockZone::from_vars(Some("nonsense".into())),
            ClockZone::Local
        );
        assert_eq!(ClockZone::from_vars(Some("utc".into())), ClockZone::Utc);
        // Case and surrounding whitespace are not the operator's problem.
        assert_eq!(ClockZone::from_vars(Some(" UTC ".into())), ClockZone::Utc);
        assert_eq!(ClockZone::from_vars(Some("Local".into())), ClockZone::Local);
        assert_eq!(ClockZone::from_name("utc"), Some(ClockZone::Utc));
        assert_eq!(ClockZone::from_name("bogus"), None);
    }

    /// #772 §2: `Enter` on the panel's open row is how an operator finally SEES a background job's
    /// output — the row said "running" and nothing else.
    ///
    /// A shell row opens a tail of the file its producer already writes: the pane shows the job's
    /// newest lines, the header says which row this is and how to get back, and the panel shuts on
    /// the way through so `Esc` can never return to a list already chosen from.
    #[tokio::test]
    async fn opening_a_shell_row_tails_its_output_file() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        let path = tmp_output("shell", b"SHELL_TAIL_FIRST\nSHELL_TAIL_NEWEST\n");
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row(
                "s1",
                "SHELL_RUNNING_LINT",
                crate::KIND_SHELL,
                Some(path),
            )],
        })
        .await;
        ui.toggle_background_tasks();
        assert!(ui.background_list_open(), "precondition: the panel is up");

        ui.open_background_row();

        assert!(ui.tail_view_open(), "enter did not open the shell's tail");
        assert!(
            !ui.background_list_open(),
            "opening a row must close the panel it was chosen from"
        );
        let text = frame(&ui);
        assert!(
            text.contains("SHELL_TAIL_FIRST") && text.contains("SHELL_TAIL_NEWEST"),
            "the pane must show the file's lines:\n{text}"
        );
        assert!(
            !text.contains("background tasks"),
            "the panel must be gone, not drawn under the tail:\n{text}"
        );
        let header = text.lines().next().unwrap_or_default().to_string();
        assert!(
            header.contains("shell") && header.contains("SHELL_RUNNING_LINT"),
            "the header must name the kind and the row:\n{header}"
        );
        assert!(
            header.contains("esc main"),
            "the header must name the way back:\n{header}"
        );

        witness(&format!("WITNESS #772-tail: header={header:?}"));
    }

    /// #772 §2: the tail FOLLOWS the job. A background shell writes its file from its own process,
    /// so nothing in the renderer is told when it does — the next frame must read the newest bytes
    /// without an event to prompt it.
    #[tokio::test]
    async fn a_tailed_file_shows_lines_written_after_the_view_opened() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        let path = tmp_output("follow", b"TAIL_BEFORE_OPEN\n");
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row(
                "s1",
                "SHELL_RUNNING_LINT",
                crate::KIND_SHELL,
                Some(path.clone()),
            )],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        assert!(
            frame(&ui).contains("TAIL_BEFORE_OPEN"),
            "precondition: the first line must be on screen"
        );

        std::fs::write(&path, b"TAIL_BEFORE_OPEN\nTAIL_AFTER_OPEN\n").unwrap();

        let text = frame(&ui);
        assert!(
            text.contains("TAIL_AFTER_OPEN"),
            "the pane did not follow the file's new line:\n{text}"
        );
    }

    /// #772 §2: an armed `Monitor` watch opens the same way — its row carries the same output file,
    /// so the operator can read what the poller is watching rather than a description of it.
    #[tokio::test]
    async fn opening_a_monitor_row_tails_it_as_a_watch() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        let path = tmp_output("mon", b"MONITOR_TAIL_LINE\n");
        ui.emit(UiEvent::MonitorsChanged {
            count: 1,
            rows: vec![tail_row("m1", "CI_WATCH", crate::KIND_MONITOR, Some(path))],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();

        let text = frame(&ui);
        assert!(ui.tail_view_open(), "enter did not open the watch's tail");
        assert!(
            text.contains("MONITOR_TAIL_LINE"),
            "the watch's file must be on screen:\n{text}"
        );
        assert!(
            text.lines().next().unwrap_or_default().contains("monitor"),
            "the header must say the row is a watch:\n{text}"
        );
    }

    /// #242: a `WatchOutput` row opens the same tail — it carries the same output file — and says
    /// `watch` in the header, so the two kinds stay tellable apart in the view as well as in the
    /// stop path.
    #[tokio::test]
    async fn opening_a_watch_output_row_tails_it_and_names_the_kind() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        let path = tmp_output("wo", b"WATCH_OUTPUT_TAIL_LINE\n");
        ui.emit(UiEvent::MonitorsChanged {
            count: 1,
            rows: vec![tail_row("w1", "PIPELINE", crate::KIND_WATCH, Some(path))],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();

        let text = frame(&ui);
        assert!(ui.tail_view_open(), "enter did not open the watcher's tail");
        assert!(
            text.contains("WATCH_OUTPUT_TAIL_LINE"),
            "the watcher's file must be on screen:\n{text}"
        );
        assert!(
            text.lines().next().unwrap_or_default().contains("watch"),
            "the header must say the row is a watcher, not a monitor:\n{text}"
        );
    }

    /// #772 §2: an agent row opens the #387 transcript, not a tail — an agent HAS a transcript, and
    /// its tail file is the tool log, not the conversation. A `child` row whose agent has already
    /// gone degrades to a tail when it carries an output file, and to nothing when it does not;
    /// `Esc` from the tail returns to main.
    #[tokio::test]
    async fn an_agent_row_opens_its_transcript_and_escaped_rows_fall_back() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        ui.emit(UiEvent::AgentStarted {
            agent_id: "a1".into(),
            kind: "general-purpose".into(),
            label: "survey AGENT_ROW_LABEL".into(),
        })
        .await;
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row("a1", "AGENT_ROW_LABEL", crate::KIND_CHILD, None)],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        assert!(
            ui.agent_view_open() && !ui.tail_view_open(),
            "a live agent row must open its transcript, not a tail"
        );
        ui.to_main();
        assert!(!ui.agent_view_open(), "precondition: back on main");

        // The same row with the agent gone: a child row falls back on the file it has.
        let path = tmp_output("orphan", b"ORPHAN_OUTPUT\n");
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row(
                "gone",
                "ORPHAN_ROW",
                crate::KIND_CHILD,
                Some(path),
            )],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        assert!(
            ui.tail_view_open(),
            "a child row with no live agent must fall back to its file"
        );
        assert!(
            frame(&ui).contains("ORPHAN_OUTPUT"),
            "the fallback tail must show the file"
        );
        ui.to_main();
        assert!(!ui.tail_view_open(), "main must be reachable again");

        // No agent and no file: opening it must not strand an empty pane, so the panel stays up.
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row("nit", "EMPTY_ROW", crate::KIND_CHILD, None)],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        assert!(
            ui.background_list_open() && !ui.tail_view_open(),
            "a row with neither a live agent nor a file must open nothing"
        );
    }

    /// #772 §2: the reader's edges — a file a job has not written yet says so instead of drawing a
    /// silent empty pane, a byte that is not UTF-8 does not blank the view, and the read is capped
    /// from the END so a long-running job cannot cost more than the newest lines.
    #[tokio::test]
    async fn a_tail_waits_survives_bad_bytes_and_keeps_the_newest_lines() {
        let ui = TuiUi::new(TestBackend::new(100, 20));
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row("s1", "WAITING_ROW", crate::KIND_SHELL, None)],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        // No path at all: the row said nothing about where its output goes.
        assert!(
            frame(&ui).contains("no output file"),
            "a row without a path must say so"
        );
        ui.to_main();

        // A path that does not exist yet: a job is spawned before it prints.
        let missing = std::env::temp_dir().join("jack-tui-772-definitely-absent.log");
        let _ = std::fs::remove_file(&missing);
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row(
                "s2",
                "WAITING_ROW",
                crate::KIND_SHELL,
                Some(missing),
            )],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        assert!(
            frame(&ui).contains("waiting for output"),
            "an unwritten file must read as waiting, not as an empty pane"
        );
        ui.to_main();

        // Invalid UTF-8 beside real text: the text must still be drawn.
        let path = tmp_output("lossy", b"LOSSLESS_BEFORE\n\xff\xfe\nLOSSLESS_AFTER\n");
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row("s3", "LOSSY_ROW", crate::KIND_SHELL, Some(path))],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        let text = frame(&ui);
        assert!(
            text.contains("LOSSLESS_BEFORE") && text.contains("LOSSLESS_AFTER"),
            "a non-UTF-8 byte must not blank the pane:\n{text}"
        );

        // More lines than the window keeps, and more bytes than the read takes: the NEWEST ones are
        // what an operator opens a live job for, so they must be the ones that survive.
        let mut body = String::new();
        for i in 0..(TAIL_LINES + 50) {
            body.push_str(&format!("LINE_{i}\n"));
        }
        body.push_str("TAIL_LAST_LINE\n");
        let path = tmp_output("cap", body.as_bytes());
        ui.emit(UiEvent::BackgroundTasksChanged {
            count: 1,
            rows: vec![tail_row("s4", "CAP_ROW", crate::KIND_SHELL, Some(path))],
        })
        .await;
        ui.toggle_background_tasks();
        ui.open_background_row();
        let text = frame(&ui);
        assert!(
            text.contains("TAIL_LAST_LINE"),
            "the newest line must survive the cap:\n{text}"
        );
        assert!(
            !text.contains("LINE_0\n"),
            "the oldest lines must fall outside the window:\n{text}"
        );
    }

    /// #758: the host's own offset comes from the C library, which is the only thing that knows
    /// `TZ` and the DST rules. This asserts a SANE RANGE, not a particular zone -- the job's zone
    /// is not this test's business, and pinning one would fail on another host.
    #[test]
    fn the_local_offset_is_a_plausible_seconds_east() {
        let offset = local_offset_secs(1_796_277_600).expect("a Linux host has a readable zone");
        assert!(
            (-18 * 3_600..=18 * 3_600).contains(&offset),
            "an offset outside +/-18h is not a time zone: {offset}"
        );
    }
}
