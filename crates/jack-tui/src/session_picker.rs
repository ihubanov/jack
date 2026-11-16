//! The `/takeover session` picker (#589) — the interactive surface for choosing a stored session.
//!
//! The rows are **passed in**, never read here: jack-cli scans the tree and pre-formats every field,
//! so this module never touches the filesystem and cannot invent a session that is not there. It
//! renders the list, the cursor, the filter and the detail view; it returns a **row id**, and
//! importing is the driver's job — the same seam `/model` (#507) and `/rewind` (#232) follow.
//!
//! Two states: the **list**, and the **detail** view for one row (`i` or Enter opens it). `/` starts
//! filtering by name, cwd or id; `t` or Enter in the detail view returns the id to import. Nothing
//! here knows how a session is imported or where it lives.

use serde::{Deserialize, Serialize};

use crate::keymap::{Key, KeyCode};

/// How many rows `PageUp`/`PageDown` and Space move.
///
/// The picker is handed rows, not a terminal, so a fixed page is the honest choice: it is the same
/// number on any terminal height, and the arrows still reach row 1 from anywhere.
const PAGE: i32 = 10;

/// One stored session, already formatted for display by the caller.
///
/// Every display field is a `String` prepared by jack-cli (`human_bytes`, `format_modified`,
/// `elide`), so the picker lays out columns without re-deriving a size or a time — that is what
/// keeps this from becoming a second formatter that drifts from `session list`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    /// The session id — what the driver imports and what `--resume` takes.
    pub id: String,
    /// The human name, or `-` when the transcript recorded none.
    pub name: String,
    /// The working directory the session was recorded in, or `(no cwd)`.
    pub cwd: String,
    /// A human size (`12.4 MB`), formatted by the caller.
    pub size: String,
    /// The last-modified time, formatted by the caller.
    pub modified: String,
    /// How many records the bounded summary read saw.
    pub records: usize,
    /// The first timestamp in the transcript, if it carried one.
    pub first_ts: Option<String>,
    /// The last timestamp in the transcript, if it carried one.
    pub last_ts: Option<String>,
    /// Whether Jack already holds a copy of this session.
    pub imported: bool,
}

/// What the `/takeover session` picker returned (#589).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionChoice {
    /// Import this session, then offer `jack --resume <id>`.
    Import {
        /// The session id to import.
        id: String,
    },
    /// The human dismissed the picker; nothing is imported.
    Cancel,
}

/// The picker's presentation state: the rows, the filter, and which view is showing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionPicker {
    rows: Vec<SessionRow>,
    filter: String,
    editing: bool,
    detail: bool,
}

impl SessionPicker {
    /// Build a picker over `rows`, showing the list with no filter.
    #[must_use]
    pub fn new(rows: Vec<SessionRow>) -> Self {
        Self {
            rows,
            filter: String::new(),
            editing: false,
            detail: false,
        }
    }

    /// How many rows the current filter leaves visible.
    #[must_use]
    pub fn visible_len(&self) -> usize {
        self.visible().len()
    }

    /// Whether the filter is being edited (every typed character is text, not a command).
    #[must_use]
    pub fn is_editing_filter(&self) -> bool {
        self.editing
    }

    /// Whether the detail view is showing.
    #[must_use]
    pub fn is_detail(&self) -> bool {
        self.detail
    }

    /// The current filter text.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Begin filtering: subsequent characters append to the filter.
    pub fn begin_filter(&mut self) {
        self.editing = true;
    }

    /// Stop filtering, keeping the text (so the narrowed list stays on screen).
    pub fn end_filter(&mut self) {
        self.editing = false;
    }

    /// Append one character to the filter.
    pub fn filter_push(&mut self, c: char) {
        self.filter.push(c);
    }

    /// Drop the filter's last character; an empty filter stays empty.
    pub fn filter_pop(&mut self) {
        self.filter.pop();
    }

    /// Open the detail view for the selected row, if the selection is on a row.
    pub fn open_detail(&mut self) {
        self.detail = true;
    }

    /// Close the detail view and return to the list.
    pub fn close_detail(&mut self) {
        self.detail = false;
    }

    /// The indices into `rows` that the filter leaves visible, in row order.
    ///
    /// A blank filter matches everything. Matching is a **case-insensitive substring** over the
    /// name, the cwd and the id — the same posture the slash menu takes (#289): a filter narrows,
    /// it does not score, so what stays on screen is predictable.
    #[must_use]
    pub fn visible(&self) -> Vec<usize> {
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                needle.is_empty()
                    || row.name.to_lowercase().contains(&needle)
                    || row.cwd.to_lowercase().contains(&needle)
                    || row.id.to_lowercase().contains(&needle)
            })
            .map(|(index, _)| index)
            .collect()
    }

    /// The row at a **1-based** cursor position over the *visible* list.
    ///
    /// This is the one lookup that must never use the raw row index: a filtered list showing 3 of
    /// 25 rows would otherwise return the wrong session, which is the bug this indirection exists
    /// to prevent.
    #[must_use]
    pub fn row_at(&self, selected: usize) -> Option<&SessionRow> {
        if selected == 0 {
            return None;
        }
        let visible = self.visible();
        visible.get(selected - 1).map(|index| &self.rows[*index])
    }

    /// The overlay's rows, with the **1-based** `selected` row carrying the `❯` cursor.
    #[must_use]
    pub fn lines_with_cursor(&self, selected: usize) -> Vec<String> {
        if self.detail {
            return self.detail_lines(selected);
        }
        let visible = self.visible();
        let mut lines = vec![self.header_line()];
        if visible.is_empty() {
            lines.push("  (no session matches the filter)".to_string());
            lines.push(String::new());
            lines.push("q to quit".to_string());
            return lines;
        }
        for (offset, index) in visible.iter().enumerate() {
            let row = &self.rows[*index];
            let cursor = if offset + 1 == selected {
                "\u{276f}"
            } else {
                " "
            };
            let held = if row.imported { " [held]" } else { "" };
            lines.push(format!(
                "{cursor} {}  {}  {}  {:>8}  {}{held}",
                row.id,
                elide(&row.name, 24),
                elide(&row.modified, 16),
                row.size,
                elide(&row.cwd, 30)
            ));
        }
        lines.push(String::new());
        lines.push(
            "\u{2191}\u{2193} navigate \u{b7} / filter \u{b7} i detail \u{b7} t import \u{b7} q quit"
                .to_string(),
        );
        lines
    }

    /// Resolve a **1-based** selection to the driver's choice.
    ///
    /// A selection that is not on a row cancels — selecting nothing must never import a session.
    #[must_use]
    pub fn resolve(&self, selected: usize) -> SessionChoice {
        match self.row_at(selected) {
            Some(row) => SessionChoice::Import { id: row.id.clone() },
            None => SessionChoice::Cancel,
        }
    }

    /// Apply one key, moving `selected` and returning a choice only when the key resolves.
    ///
    /// This is the picker's whole key grammar, kept here rather than in a renderer so it can be
    /// unit-tested without a terminal — a bug in it would otherwise only show up in a pty capture.
    /// It is also what lets the same grammar serve the in-session overlay and a standalone run.
    ///
    /// The order of the three branches is load-bearing:
    /// 1. **filter editing** first, so `q` and `t` are text while the operator is typing a filter;
    /// 2. **resolution** next, since import/cancel close the picker and must never also move it;
    /// 3. **switches and movement** last, which all leave it open.
    pub fn handle_key(&mut self, key: Key, selected: &mut usize) -> Option<SessionChoice> {
        let plain = !key.ctrl && !key.alt;
        debug_assert!(*selected >= 1, "the cursor is 1-based");
        if self.editing {
            match key.code {
                KeyCode::Enter | KeyCode::Esc => self.editing = false,
                KeyCode::Backspace => self.filter_pop(),
                KeyCode::Char(c) if plain => self.filter_push(c),
                _ => {}
            }
            return None;
        }
        let resolution = match (key.code, plain) {
            // Esc on the LIST quits; in the DETAIL view it steps back instead (branch 3).
            (KeyCode::Esc, _) if !self.detail => Some(SessionChoice::Cancel),
            (KeyCode::Char('q'), true) => Some(SessionChoice::Cancel),
            (KeyCode::Char('t'), true) => Some(self.resolve(*selected)),
            // Enter imports from the detail view, and opens it from the list.
            (KeyCode::Enter, _) if self.detail => Some(self.resolve(*selected)),
            _ => None,
        };
        if resolution.is_some() {
            return resolution;
        }
        let mut delta = 0_i32;
        match (key.code, plain) {
            (KeyCode::Esc, _) => self.detail = false,
            (KeyCode::Char('/'), true) => self.editing = true,
            (KeyCode::Enter, _) | (KeyCode::Char('i'), true) => self.detail = true,
            (KeyCode::Up, _) | (KeyCode::Char('k'), true) => delta = -1,
            (KeyCode::Down, _) | (KeyCode::Char('j'), true) => delta = 1,
            (KeyCode::PageUp, _) => delta = -PAGE,
            (KeyCode::PageDown, _) | (KeyCode::Char(' '), true) => delta = PAGE,
            _ => {}
        }
        if delta != 0 {
            // The clamp is over the VISIBLE rows: with a filter on, a cursor free to walk past them
            // would resolve to a session the operator cannot see.
            let n = self.visible_len().max(1) as i32;
            *selected = ((*selected as i32) + delta).clamp(1, n) as usize;
        }
        None
    }

    /// The first line: how many sessions, and the filter when one is active.
    fn header_line(&self) -> String {
        let visible = self.visible_len();
        if self.filter.is_empty() {
            format!("sessions: {}", self.rows.len())
        } else {
            format!(
                "sessions: {visible} of {} \u{b7} filter: {}{}",
                self.rows.len(),
                self.filter,
                if self.editing { "_" } else { "" }
            )
        }
    }

    /// The detail view for the selected row: everything the list has no room for.
    fn detail_lines(&self, selected: usize) -> Vec<String> {
        let Some(row) = self.row_at(selected) else {
            return vec!["(no session selected)".to_string()];
        };
        let detail =
            |value: Option<&str>| value.filter(|v| !v.is_empty()).unwrap_or("-").to_string();
        vec![
            format!("id:       {}", row.id),
            format!("name:     {}", row.name),
            format!("cwd:      {}", row.cwd),
            format!("size:     {}", row.size),
            format!("modified: {}", row.modified),
            format!("records:  {}", row.records),
            format!("first:    {}", detail(row.first_ts.as_deref())),
            format!("last:     {}", detail(row.last_ts.as_deref())),
            format!("imported: {}", if row.imported { "yes" } else { "no" }),
            String::new(),
            if row.imported {
                "already imported \u{b7} t to re-import \u{b7} Esc back".to_string()
            } else {
                "t or Enter to import \u{b7} Esc back".to_string()
            },
        ]
    }
}

/// Run the picker as a **standalone** full-screen list until it resolves (#589).
///
/// This is the `jack takeover session` path on a TTY: it takes the terminal, loops on the same
/// [`SessionPicker::handle_key`] grammar the in-session overlay uses, and restores the screen
/// before returning — so the two surfaces cannot disagree about what a keystroke means, and only
/// the *rendering host* differs.
///
/// The rows are passed in: this function never reads the filesystem, because the caller has
/// already scanned and formatted them. Returns [`SessionChoice::Cancel`] if the terminal cannot be
/// set up, which degrades to "nothing imported" rather than failing the command.
#[cfg(feature = "tui")]
#[must_use]
pub fn run(rows: Vec<SessionRow>) -> SessionChoice {
    use crossterm::event::{self, Event, KeyEventKind};
    use crossterm::terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
    };
    use ratatui::backend::CrosstermBackend;
    use ratatui::Terminal;

    let restore = || {
        let _ = disable_raw_mode();
        let _ = crossterm::execute!(
            std::io::stdout(),
            LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    };
    if enable_raw_mode().is_err() {
        return SessionChoice::Cancel;
    }
    if crossterm::execute!(
        std::io::stdout(),
        EnterAlternateScreen,
        crossterm::cursor::Hide
    )
    .is_err()
    {
        restore();
        return SessionChoice::Cancel;
    }
    let Ok(mut terminal) = Terminal::new(CrosstermBackend::new(std::io::stdout())) else {
        restore();
        return SessionChoice::Cancel;
    };
    let mut picker = SessionPicker::new(rows);
    let mut selected: usize = 1;
    let outcome = loop {
        let lines = picker.lines_with_cursor(selected);
        if terminal
            .draw(|f| {
                use ratatui::widgets::{Block, Borders, Paragraph};
                let title = if picker.is_detail() {
                    "sessions \u{b7} detail"
                } else {
                    "sessions"
                };
                let block = Block::default().borders(Borders::ALL).title(title);
                f.render_widget(Paragraph::new(lines.join("\n")).block(block), f.area());
            })
            .is_err()
        {
            break SessionChoice::Cancel;
        }
        let Ok(Event::Key(k)) = event::read() else {
            // A non-key event (a mouse report, a resize) is not a decision; keep the list up.
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        let Some(code) = translate(k.code) else {
            continue;
        };
        let key = Key {
            code,
            ctrl: k
                .modifiers
                .contains(crossterm::event::KeyModifiers::CONTROL),
            alt: k.modifiers.contains(crossterm::event::KeyModifiers::ALT),
            shift: k.modifiers.contains(crossterm::event::KeyModifiers::SHIFT),
        };
        if let Some(choice) = picker.handle_key(key, &mut selected) {
            break choice;
        }
    };
    restore();
    outcome
}

/// Map a crossterm key to this module's [`KeyCode`], or `None` for keys the picker has no
/// meaning for — which are swallowed rather than treated as a decision.
#[cfg(feature = "tui")]
fn translate(code: crossterm::event::KeyCode) -> Option<KeyCode> {
    use crossterm::event::KeyCode as C;
    Some(match code {
        C::Enter => KeyCode::Enter,
        C::Esc => KeyCode::Esc,
        C::Up => KeyCode::Up,
        C::Down => KeyCode::Down,
        C::PageUp => KeyCode::PageUp,
        C::PageDown => KeyCode::PageDown,
        C::Backspace => KeyCode::Backspace,
        C::Char(c) => KeyCode::Char(c),
        _ => return None,
    })
}

/// Truncate to `width` characters with a trailing `\u{2026}`, counting characters not bytes.
fn elide(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let keep = width.saturating_sub(1);
    let mut out: String = text.chars().take(keep).collect();
    out.push('\u{2026}');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, name: &str, cwd: &str) -> SessionRow {
        SessionRow {
            id: id.to_string(),
            name: name.to_string(),
            cwd: cwd.to_string(),
            size: "1.2 MB".into(),
            modified: "2025-01-02 03:04".into(),
            records: 7,
            first_ts: Some("2025-01-02T03:00:00Z".into()),
            last_ts: Some("2025-01-02T03:04:00Z".into()),
            imported: false,
        }
    }

    fn picker() -> SessionPicker {
        SessionPicker::new(vec![
            row("aaaa-1", "fix the parser", "/home/u/proj"),
            row("bbbb-2", "add the picker", "/home/u/tools"),
            row("cccc-3", "unrelated work", "/srv/data"),
        ])
    }

    /// The list names every session and exactly one row carries the cursor, and it MOVES with the
    /// selection rather than being pinned to row 1.
    #[test]
    fn the_list_shows_every_session_and_the_cursor_follows_the_selection() {
        let p = picker();
        let lines = p.lines_with_cursor(1);
        let text = lines.join("\n");
        for id in ["aaaa-1", "bbbb-2", "cccc-3"] {
            assert!(text.contains(id), "row {id} missing: {text}");
        }
        assert_eq!(text.matches('\u{276f}').count(), 1, "{text}");

        let moved = p.lines_with_cursor(2).join("\n");
        assert_eq!(moved.matches('\u{276f}').count(), 1, "{moved}");
        assert!(
            moved
                .lines()
                .any(|l| l.starts_with('\u{276f}') && l.contains("bbbb-2")),
            "the cursor follows the selection: {moved}"
        );
    }

    /// The filter narrows by name, cwd and id, case-insensitively, and a blank filter shows all.
    #[test]
    fn the_filter_narrows_by_name_cwd_and_id() {
        let mut p = picker();
        assert_eq!(p.visible_len(), 3, "a blank filter matches everything");

        p.filter_push('P');
        p.filter_push('I');
        p.filter_push('C');
        // Only "add the picker" carries "pic"; the uppercase filter proves case-insensitivity.
        assert_eq!(p.visible(), vec![1], "name match is case-insensitive");

        p.filter_pop();
        p.filter_pop();
        p.filter_pop();
        assert_eq!(
            p.visible_len(),
            3,
            "an emptied filter shows everything again"
        );

        for c in "srv".chars() {
            p.filter_push(c);
        }
        assert_eq!(p.visible(), vec![2], "cwd match");

        p.filter_pop();
        p.filter_pop();
        p.filter_pop();
        for c in "aaaa".chars() {
            p.filter_push(c);
        }
        assert_eq!(p.visible(), vec![0], "id match");
    }

    /// The one bug this indirection exists to prevent: a cursor in a FILTERED list must resolve to
    /// the row the user can see, not to the row at that index in the unfiltered list.
    #[test]
    fn a_cursor_in_a_filtered_list_resolves_to_the_visible_row() {
        let mut p = picker();
        // Narrow to the last two rows (cwd `/home/u`), leaving the third out.
        for c in "/home/u".chars() {
            p.filter_push(c);
        }
        assert_eq!(p.visible(), vec![0, 1]);
        assert_eq!(
            p.resolve(2),
            SessionChoice::Import {
                id: "bbbb-2".into()
            },
            "selection 2 of the filtered list is the second VISIBLE row"
        );
        // And a position past the filtered list cancels rather than reaching into hidden rows.
        assert_eq!(p.resolve(3), SessionChoice::Cancel);
    }

    /// Resolving off the end cancels; nothing resolves to an import by accident.
    #[test]
    fn a_selection_that_is_not_on_a_row_cancels() {
        let p = picker();
        assert_eq!(p.resolve(0), SessionChoice::Cancel);
        assert_eq!(p.resolve(4), SessionChoice::Cancel);
        assert_eq!(
            p.resolve(1),
            SessionChoice::Import {
                id: "aaaa-1".into()
            }
        );
    }

    /// The detail view carries every field the list has no room for, including whether the session
    /// was already imported.
    #[test]
    fn the_detail_view_shows_the_fields_the_list_omits() {
        let mut p = picker();
        p.open_detail();
        let text = p.lines_with_cursor(2).join("\n");
        for needle in [
            "bbbb-2",
            "add the picker",
            "/home/u/tools",
            "1.2 MB",
            "7",
            "2025-01-02T03:00:00Z",
            "2025-01-02T03:04:00Z",
            "imported: no",
        ] {
            assert!(text.contains(needle), "detail missing {needle}: {text}");
        }
        p.close_detail();
        assert!(
            !p.lines_with_cursor(2).join("\n").contains("imported:"),
            "Esc must return to the list"
        );
    }

    /// While the filter is being edited, `q` and `t` are text rather than commands — the state the
    /// key reader keys off.
    #[test]
    fn editing_the_filter_is_a_distinct_state() {
        let mut p = picker();
        assert!(!p.is_editing_filter());
        p.begin_filter();
        assert!(p.is_editing_filter());
        p.filter_push('q');
        assert_eq!(p.filter(), "q", "q is text while filtering");
        p.end_filter();
        assert!(!p.is_editing_filter());
        assert_eq!(p.filter(), "q", "ending the filter keeps its text");
    }

    /// An empty source tree paints a message rather than an empty box, and quitting is still
    /// offered.
    #[test]
    fn an_empty_list_says_so() {
        let p = SessionPicker::new(Vec::new());
        let text = p.lines_with_cursor(1).join("\n");
        assert!(text.contains("no session matches"), "{text}");
        assert!(text.contains("quit"), "{text}");
        assert_eq!(p.resolve(1), SessionChoice::Cancel);
    }

    fn key(code: KeyCode) -> Key {
        Key {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    /// The movement keys the issue names move ONE row each and stop at the ends, and `j`/`k` are
    /// the same action as the arrows.
    #[test]
    fn j_k_and_the_arrows_move_one_row_and_clamp() {
        let mut p = picker();
        let mut sel = 1;
        assert_eq!(p.handle_key(key(KeyCode::Down), &mut sel), None);
        assert_eq!(sel, 2, "Down moves one row");
        assert_eq!(p.handle_key(key(KeyCode::Char('j')), &mut sel), None);
        assert_eq!(sel, 3, "j is the same as Down");
        assert_eq!(p.handle_key(key(KeyCode::Char('j')), &mut sel), None);
        assert_eq!(sel, 3, "the cursor stops at the last row");
        assert_eq!(p.handle_key(key(KeyCode::Char('k')), &mut sel), None);
        assert_eq!(sel, 2, "k is the same as Up");
        assert_eq!(p.handle_key(key(KeyCode::Up), &mut sel), None);
        assert_eq!(sel, 1, "the cursor stops at the first row");
    }

    /// Paging and Space move by a page but never past the ends, and Escape on the LIST quits while
    /// on the DETAIL view it steps back.
    #[test]
    fn paging_and_escape_respect_the_view() {
        let mut p = picker();
        let mut sel = 1;
        p.handle_key(key(KeyCode::PageDown), &mut sel);
        assert_eq!(sel, 3, "a page past the end clamps to the last row");
        p.handle_key(key(KeyCode::PageUp), &mut sel);
        assert_eq!(sel, 1, "a page back clamps to the first row");

        // On the list, Esc is a CANCEL — the picker closes and imports nothing.
        assert_eq!(
            p.handle_key(key(KeyCode::Esc), &mut sel),
            Some(SessionChoice::Cancel),
            "Esc on the list quits"
        );

        // In the detail view, Esc steps BACK to the list instead of quitting.
        let mut p = picker();
        let mut sel = 2;
        p.handle_key(key(KeyCode::Char('i')), &mut sel);
        assert!(p.is_detail(), "i opens the detail view");
        assert_eq!(p.handle_key(key(KeyCode::Esc), &mut sel), None);
        assert!(
            !p.is_detail(),
            "Esc steps back to the list, it does not quit"
        );
    }

    /// `t` imports the SELECTED row, and in the detail view Enter does the same — while on the list
    /// Enter opens the detail view rather than importing.
    #[test]
    fn t_and_enter_import_only_where_the_issue_says() {
        let mut p = picker();
        let mut sel = 2;
        assert_eq!(
            p.handle_key(key(KeyCode::Char('t')), &mut sel),
            Some(SessionChoice::Import {
                id: "bbbb-2".to_string()
            }),
            "t imports the row under the cursor"
        );

        // On the list, Enter opens the detail view and imports NOTHING.
        let mut p = picker();
        let mut sel = 2;
        assert_eq!(p.handle_key(key(KeyCode::Enter), &mut sel), None);
        assert!(p.is_detail(), "Enter on the list opens the detail view");

        // In the detail view it imports the row the view is showing.
        assert_eq!(
            p.handle_key(key(KeyCode::Enter), &mut sel),
            Some(SessionChoice::Import {
                id: "bbbb-2".to_string()
            }),
            "Enter in the detail view imports"
        );
    }

    /// `q` quits from the list, and while the filter is being EDITED the same key is text — the
    /// one case where a command key must not fire.
    #[test]
    fn q_quits_but_only_when_the_filter_is_not_being_edited() {
        let mut p = picker();
        let mut sel = 1;
        p.handle_key(key(KeyCode::Char('/')), &mut sel);
        assert!(p.is_editing_filter(), "/ starts filtering");
        assert_eq!(
            p.handle_key(key(KeyCode::Char('q')), &mut sel),
            None,
            "q is TEXT while filtering"
        );
        assert_eq!(p.filter(), "q");
        p.handle_key(key(KeyCode::Enter), &mut sel);
        assert!(!p.is_editing_filter(), "Enter ends the filter");
        assert_eq!(
            p.handle_key(key(KeyCode::Char('q')), &mut sel),
            Some(SessionChoice::Cancel),
            "with the filter closed, q quits again"
        );
    }

    /// The safety property the whole cursor indirection exists for: with a filter on, the keys can
    /// only select a row the operator can SEE — so import can never reach a hidden session.
    #[test]
    fn the_cursor_cannot_reach_a_filtered_out_session() {
        let mut p = picker();
        let mut sel = 1;
        p.handle_key(key(KeyCode::Char('/')), &mut sel);
        for c in "srv".chars() {
            p.handle_key(key(KeyCode::Char(c)), &mut sel);
        }
        p.handle_key(key(KeyCode::Enter), &mut sel);
        assert_eq!(p.visible_len(), 1, "only one row matches");

        // Both ends clamp onto the single visible row, never onto a hidden neighbour.
        p.handle_key(key(KeyCode::Down), &mut sel);
        assert_eq!(
            p.resolve(sel),
            SessionChoice::Import {
                id: "cccc-3".to_string()
            },
            "Down stays on the only visible row"
        );
        p.handle_key(key(KeyCode::Up), &mut sel);
        assert_eq!(
            p.resolve(sel),
            SessionChoice::Import {
                id: "cccc-3".to_string()
            },
            "Up stays on it too"
        );
    }
}
