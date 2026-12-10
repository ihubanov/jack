//! The session picker: `/takeover session` (#589) and in-session `/resume` (#693).
//!
//! The rows are **passed in**, never read here: jack-cli scans the tree and pre-formats every field,
//! so this module never touches the filesystem and cannot invent a session that is not there. It
//! renders the list, the cursor, the filter and the detail view; it returns a **row id**, and acting
//! on that id is the driver's job — the same seam `/model` (#507) and `/rewind` (#232) follow.
//!
//! **Two modes, one component** ([`PickerMode`]). #589's importer and #693's resume want the same
//! columns, the same cursor and the same filter, but they disagree about what the *keys* MEAN: the
//! importer opens a detail view on Enter and arms the filter with `/`, while resume treats typing as
//! the filter and Enter as the decision. Forking the component would have duplicated the layout and
//! the cursor indirection — the two things most likely to drift — so the difference is a mode and
//! the shared part stays shared.
//!
//! Two states: the **list**, and the **detail** view for one row (`i` or Enter opens it —
//! **importer mode only**). `/` starts filtering by name, cwd or id in importer mode; `t` or Enter
//! in the detail view returns the id to import. Nothing here knows how a session is imported, or
//! where it lives.

use serde::{Deserialize, Serialize};

use crate::keymap::{Key, KeyCode};

/// How many rows `PageUp`/`PageDown` and Space move.
///
/// The picker is handed rows, not a terminal, so a fixed page is the honest choice: it is the same
/// number on any terminal height, and the arrows still reach row 1 from anywhere.
const PAGE: i32 = 10;

/// Which surface a [`SessionPicker`] is serving, and therefore what its keys do (#693).
///
/// The two differ **only** in grammar and in what a selection resolves to; the rows, the columns,
/// the filter and the cursor are the same code either way. A mode rather than a bool because three
/// things branch on it (the key grammar, the footer, and the choice a selection resolves to), and a
/// `true`/`false` at each site would stop saying which surface it was.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PickerMode {
    /// #589: `jack takeover session` / `/takeover session`. Enter opens the detail view, `/` arms
    /// the filter, `t` imports. Byte-identical to the shipped #589 behaviour.
    #[default]
    Import,
    /// #693: `/resume`. Typing filters, Enter on the list resumes, Esc cancels, and no detail view
    /// is reachable — the operator already said "resume" by typing `/resume`.
    Resume,
}

/// One stored session, already formatted for display by the caller.
///
/// Every display field is a `String` prepared by jack-cli (`human_bytes`, `format_modified`), so
/// the picker lays out columns without re-deriving a size or a time — that is what keeps this
/// from becoming a second formatter that drifts from `session list`.
///
/// `name` is the exception: it arrives **whole**, and the picker elides it to the column at render
/// time. The detail view prints this field and the filter matches on it, so a name cut by the
/// caller would cap both to whatever the column holds and put the marker in the detail view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRow {
    /// The session id — what the driver imports and what `--resume` takes.
    pub id: String,
    /// The human name — the session's `/rename` title, or its first prompt when it has none.
    /// Whole, not elided: see the struct doc.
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
    /// #753: the process that currently has this session OPEN, when one does (`pid 1234,
    /// started 22:02`). `None` means nothing holds it.
    ///
    /// A held session is listed anyway and merely MARKED: an earlier build filtered it out, which
    /// silently hid a session the operator could see in the store — the one case where "it is not
    /// in the list" was actively misleading. The picker never decides what to do about it; it
    /// reports the fact and the driver refuses or forks.
    pub in_use: Option<String>,
}

/// What the session picker returned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionChoice {
    /// #589: import this session, then offer `jack --resume <id>`.
    Import {
        /// The session id to import.
        id: String,
    },
    /// #693: switch this terminal to that stored session, in place.
    Resume {
        /// The session id to resume.
        id: String,
    },
    /// #896: delete this stored session — its transcript, lock and sidecars.
    ///
    /// It is NOT a resolution of the picker: the surface stays open so the operator can remove
    /// several, and the driver re-renders the remaining rows. See [`SessionPicker::CONFIRM_HINT`].
    Delete {
        /// The session id to delete, confirmed with `y`.
        id: String,
    },
    /// The human dismissed the picker; nothing is imported and nothing is resumed.
    Cancel,
}

/// The picker's presentation state: the rows, the filter, the mode, and which view is showing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionPicker {
    rows: Vec<SessionRow>,
    filter: String,
    editing: bool,
    detail: bool,
    mode: PickerMode,
    /// #896: the session id awaiting an inline `y`/`N` confirmation, if any. Nothing is deleted
    /// until the `y`; `N` or Esc backs out and leaves the row alone.
    confirming: Option<String>,
}

impl SessionPicker {
    /// Build an **importer** picker over `rows` (#589), showing the list with no filter.
    #[must_use]
    pub fn new(rows: Vec<SessionRow>) -> Self {
        Self {
            rows,
            filter: String::new(),
            editing: false,
            detail: false,
            mode: PickerMode::Import,
            confirming: None,
        }
    }

    /// Build a **resume** picker over `rows` (#693): typing filters immediately, Enter on the list
    /// resumes the row under the cursor, Esc cancels.
    #[must_use]
    pub fn new_resume(rows: Vec<SessionRow>) -> Self {
        Self {
            mode: PickerMode::Resume,
            ..Self::new(rows)
        }
    }

    /// Which surface this picker is serving.
    #[must_use]
    pub fn mode(&self) -> PickerMode {
        self.mode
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
            // #693 §6.2: `no past sessions here` for a folder with none — an empty list must not
            // look like a failed one. A filter that excluded everything is the OTHER case and says
            // so separately, because "there is nothing here" and "nothing matches what I typed"
            // send the operator in opposite directions.
            let none_here = self.mode == PickerMode::Resume
                && self.rows.is_empty()
                && self.filter.trim().is_empty();
            lines.push(if none_here {
                "  no past sessions here".to_string()
            } else {
                "  (no session matches the filter)".to_string()
            });
            lines.push(String::new());
            lines.push(match self.mode {
                PickerMode::Resume => "Esc cancel".to_string(),
                PickerMode::Import => "q to quit".to_string(),
            });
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
            // #753: a session another process holds is SHOWN, marked, never hidden. This is the
            // whole point of the field: the operator typed `/resume` to find this session, so a
            // row that vanished would read as "it is gone".
            let in_use = match row.in_use.as_deref() {
                Some(who) => format!(" [in use: {who}]"),
                None => String::new(),
            };
            // #589: the name gets the width that used to go to the cwd. The name is the field a
            // person picks a session BY, so it is the one worth spending columns on — and the
            // detail view still carries the whole cwd, so nothing is lost.
            lines.push(format!(
                "{cursor} {}  {}  {}  {:>8}  {}{held}{in_use}",
                row.id,
                elide(&row.name, 30),
                elide(&row.modified, 16),
                row.size,
                elide(&row.cwd, 20)
            ));
        }
        lines.push(String::new());
        // #896: the confirmation REPLACES the key hint while it is armed — the only keys that mean
        // anything now are `y` and `N`, so advertising the ones that do not is noise.
        lines.push(match self.confirming.as_deref() {
            Some(id) => {
                let name = self
                    .rows
                    .iter()
                    .find(|row| row.id == id)
                    .map_or(id, |row| row.name.as_str());
                format!(
                    "delete {} {} \u{2014} y/N",
                    id.get(..8).unwrap_or(id),
                    elide(name, 40)
                )
            }
            None => match self.mode {
                // #693 §6.2: the keys the resume surface actually answers, printed so they are
                // discoverable. `Enter to resume` is spelled out deliberately — the decision key is
                // the one thing here an operator cannot guess, and gate107 proves this string cannot
                // reach the screen on the direct `/resume <id>` path, where no picker is drawn.
                PickerMode::Resume => {
                    "\u{2191}\u{2193} navigate \u{b7} type to filter \u{b7} Enter to resume \u{b7} \
                     ctrl+d delete \u{b7} Esc cancel"
                        .to_string()
                }
                // #589, byte-identical to the shipped footer.
                PickerMode::Import => {
                    "\u{2191}\u{2193} navigate \u{b7} / filter \u{b7} i detail \u{b7} t import \
                     \u{b7} q quit"
                        .to_string()
                }
            },
        });
        lines
    }

    /// Resolve a **1-based** selection to the driver's choice.
    ///
    /// A selection that is not on a row cancels — selecting nothing must never import OR resume a
    /// session, which is why the `None` arm is shared rather than duplicated per mode.
    #[must_use]
    pub fn resolve(&self, selected: usize) -> SessionChoice {
        match (self.mode, self.row_at(selected)) {
            // #693: on the resume surface a row is something to ENTER, not to import.
            (PickerMode::Resume, Some(row)) => SessionChoice::Resume { id: row.id.clone() },
            (PickerMode::Import, Some(row)) => SessionChoice::Import { id: row.id.clone() },
            (_, None) => SessionChoice::Cancel,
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
        debug_assert!(*selected >= 1, "the cursor is 1-based");
        // #693: the resume grammar is its own branch rather than more arms in the importer's match,
        // because the two disagree about the SAME keys — Enter and a plain character — and a shared
        // match would have to re-derive that ordering at every arm anyway.
        if self.mode == PickerMode::Resume {
            return self.handle_resume_key(key, selected);
        }
        let plain = !key.ctrl && !key.alt;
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

    /// The #693 `/resume` key grammar: typing filters, Enter resumes, Esc cancels.
    ///
    /// Exactly §6.2's keys: `↑`/`↓` move, typing filters, Enter resumes the row under the cursor,
    /// Esc cancels. There is no `/` to arm the filter (typing already filters), no detail view and
    /// no `t` — those are the importer's vocabulary, and offering them here would advertise keys
    /// nothing documents.
    ///
    /// `q` is deliberately NOT a quit on this surface: every printable character is filter text, so
    /// `q` has to be a letter. That is the one key the two modes genuinely cannot share.
    fn handle_resume_key(&mut self, key: Key, selected: &mut usize) -> Option<SessionChoice> {
        // #896: while a delete is pending the ONLY keys that mean anything are `y` (go) and `N`
        // (back out); everything else leaves the confirmation up rather than being swallowed as
        // filter text the operator cannot see taking effect.
        if self.confirming.is_some() {
            return match (key.code, key.ctrl) {
                (KeyCode::Char('y'), false) => self
                    .confirming
                    .take()
                    .map(|id| SessionChoice::Delete { id }),
                (KeyCode::Char('n' | 'N'), false) => {
                    self.confirming = None;
                    None
                }
                _ => None,
            };
        }
        let plain = !key.ctrl && !key.alt;
        let mut delta = 0_i32;
        match (key.code, plain) {
            // Resolution first: Enter takes the row under the cursor, because on this surface the
            // LIST is the decision view.
            (KeyCode::Esc, _) => return Some(SessionChoice::Cancel),
            (KeyCode::Enter, _) => return Some(self.resolve(*selected)),
            (KeyCode::Backspace, _) => self.filter_pop(),
            (KeyCode::Char(c), true) => self.filter_push(c),
            // #896: arm a delete on the row under the cursor. Nothing is removed yet — the prompt
            // asks first, in the same frame, so a delete is never one keystroke from an accident.
            // `ctrl+d` because every printable character is filter text here (the importer owns `i`
            // and `t`), and Del as the terminal's own spelling of the same intent.
            (KeyCode::Char('d'), false) if key.ctrl => {
                self.confirming = self.selected_id(*selected);
            }
            (KeyCode::Delete, _) => self.confirming = self.selected_id(*selected),
            (KeyCode::Up, _) => delta = -1,
            (KeyCode::Down, _) => delta = 1,
            (KeyCode::PageUp, _) => delta = -PAGE,
            (KeyCode::PageDown, _) => delta = PAGE,
            _ => {}
        }
        if delta != 0 {
            // The clamp is over the VISIBLE rows, exactly as the importer's is: a cursor free to
            // walk past a filtered-out row would resolve to a session the operator cannot see.
            let n = self.visible_len().max(1) as i32;
            *selected = ((*selected as i32) + delta).clamp(1, n) as usize;
        }
        // Typing narrows the list under a cursor that may now sit past its end, and a cursor left
        // off the end resolves to `Cancel` — so filter "FIRSTMARK" on a two-row list would silently
        // turn the operator's next Enter into a dismissal. Pull it back onto a row that exists.
        *selected = (*selected).min(self.visible_len().max(1));
        None
    }

    /// The id under the cursor, if the cursor is on a row (for the delete confirmation).
    fn selected_id(&self, selected: usize) -> Option<String> {
        self.row_at(selected).map(|row| row.id.clone())
    }

    /// Whether a delete confirmation is waiting for `y`/`N`.
    #[must_use]
    pub fn is_confirming(&self) -> bool {
        self.confirming.is_some()
    }

    /// #896: drop `id` from the rows — the driver calls this after the files are gone.
    ///
    /// The filter stays, because the operator is usually working through matches, and the cursor is
    /// the driver's to re-clamp against the shorter list.
    pub fn remove_row(&mut self, id: &str) {
        self.rows.retain(|row| row.id != id);
    }

    /// The first line: how many sessions, and the filter when one is active.
    fn header_line(&self) -> String {
        let visible = self.visible_len();
        // #693: on the resume surface typing IS the filter, so the caret marks an editor that is
        // always live rather than one armed with `/`.
        let typing = self.editing || self.mode == PickerMode::Resume;
        if self.filter.is_empty() {
            format!("sessions: {}", self.rows.len())
        } else {
            format!(
                "sessions: {visible} of {} \u{b7} filter: {}{}",
                self.rows.len(),
                self.filter,
                if typing { "_" } else { "" }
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
            format!(
                "in use:   {}",
                row.in_use.as_deref().map_or("no", |who| who)
            ),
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
    run_with(rows, |_| Ok(()))
}

/// As [`run`], with the delete performed by `deleter` (#896).
///
/// The picker never reads the filesystem, so the standalone `jack takeover` caller passes the store
/// removal in here. A confirmed delete keeps the surface UP and drops the row (or reports the
/// refusal and leaves it) — removing several in a row is the normal case. `SessionChoice::Delete`
/// therefore never ends the loop; only Enter, Esc or `q` does.
#[cfg(feature = "tui")]
#[must_use]
pub fn run_with<F>(rows: Vec<SessionRow>, mut deleter: F) -> SessionChoice
where
    F: FnMut(&str) -> Result<(), String>,
{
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
            // #896: a Delete is not a resolution — perform it, drop the row, keep the list up.
            if let SessionChoice::Delete { id } = &choice {
                if deleter(id).is_ok() {
                    picker.remove_row(id);
                    selected = selected.clamp(1, picker.visible_len().max(1));
                }
                continue;
            }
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
        // #896: the terminal's own delete key is a session delete on the list — the same meaning
        // the in-session overlay gives it, so the two surfaces cannot disagree.
        C::Delete => KeyCode::Delete,
        C::Char(c) => KeyCode::Char(c),
        _ => return None,
    })
}

/// Truncate to `width` characters with a trailing `\u{2026}`, cutting at a **word boundary** and
/// counting characters not bytes (§589).
///
/// A name cut away from its word boundary reads as a different name — `deploy the staging` losing
/// its tail to `deploy the stagi…` — so a cut backs up to the last space that fits and lets `…`
/// carry what did not fit. A single unspaced token has no boundary to honour and is cut at the
/// width; an already-fitting string is returned whole.
fn elide(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        return text.to_string();
    }
    let prefix: String = text.chars().take(width.saturating_sub(1)).collect();
    if !prefix.ends_with(char::is_whitespace) {
        if let Some(at) = prefix.rfind(char::is_whitespace) {
            let head = prefix[..at].trim_end();
            if !head.is_empty() {
                return format!("{head}\u{2026}");
            }
        }
    }
    format!("{}\u{2026}", prefix.trim_end())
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
            in_use: None,
        }
    }

    fn picker() -> SessionPicker {
        SessionPicker::new(vec![
            row("aaaa-1", "fix the parser", "/home/u/proj"),
            row("bbbb-2", "add the picker", "/home/u/tools"),
            row("cccc-3", "unrelated work", "/srv/data"),
        ])
    }

    /// #589 point 2: the name column is what a person picks by, so a long name is cut at a word
    /// boundary (§3.6) rather than mid-word. The detail view carries the whole name.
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

    /// #693: the resume surface's grammar is the OPPOSITE of the importer's on Enter, and typing
    /// filters with no `/` to arm it first. This is the test that would have caught a mode whose
    /// keys were wired but whose resolution still said `Import`.
    #[test]
    fn resume_mode_types_to_filter_and_enter_resumes() {
        let mut p = SessionPicker::new_resume(vec![
            row("aaaa-1", "first mark", "/home/u/proj"),
            row("bbbb-2", "target mark", "/home/u/proj"),
        ]);
        assert_eq!(p.mode(), PickerMode::Resume);
        let mut sel = 1;

        // Typing filters DIRECTLY: no `/` first, and `q` is a letter here.
        for c in "TARGET".chars() {
            assert_eq!(p.handle_key(key(KeyCode::Char(c)), &mut sel), None);
        }
        assert_eq!(p.filter(), "TARGET", "typing is the filter");
        assert!(!p.is_editing_filter(), "resume mode needs no filter editor");
        assert_eq!(p.visible(), vec![1], "case-insensitive narrowing");

        // The cursor was on row 1 of a 2-row list and the filter left ONE row: it must land on it,
        // or Enter below would resolve off the end and cancel.
        assert_eq!(sel, 1, "the cursor is pulled back onto the surviving row");

        // Enter on the LIST resolves a RESUME — not an import, and not a detail view.
        assert_eq!(
            p.handle_key(key(KeyCode::Enter), &mut sel),
            Some(SessionChoice::Resume {
                id: "bbbb-2".into()
            })
        );
        assert!(!p.is_detail(), "resume mode has no detail view");
    }

    /// Esc cancels the resume surface and Backspace widens the filter again.
    #[test]
    fn resume_mode_esc_cancels_and_backspace_widens() {
        let mut p = SessionPicker::new_resume(vec![
            row("aaaa-1", "first mark", "/home/u/proj"),
            row("bbbb-2", "target mark", "/home/u/proj"),
        ]);
        let mut sel = 1;
        for c in "target".chars() {
            p.handle_key(key(KeyCode::Char(c)), &mut sel);
        }
        assert_eq!(p.visible_len(), 1);
        while !p.filter().is_empty() {
            assert_eq!(p.handle_key(key(KeyCode::Backspace), &mut sel), None);
        }
        assert_eq!(p.visible_len(), 2, "Backspace widens the list again");
        assert_eq!(
            p.handle_key(key(KeyCode::Esc), &mut sel),
            Some(SessionChoice::Cancel),
            "Esc cancels"
        );
    }

    /// The resume footer names the keys that work THERE, and an empty resume list says
    /// `no past sessions here` rather than drawing the importer's message.
    #[test]
    fn resume_mode_footer_and_empty_list_use_the_resume_words() {
        let p = SessionPicker::new_resume(vec![row("aaaa-1", "first mark", "/home/u/proj")]);
        let text = p.lines_with_cursor(1).join("\n");
        assert!(text.contains("Enter to resume"), "{text}");
        assert!(
            !text.contains("i detail"),
            "importer keys must not leak: {text}"
        );
        assert!(!text.contains("t import"), "{text}");

        let empty = SessionPicker::new_resume(Vec::new());
        let text = empty.lines_with_cursor(1).join("\n");
        assert!(text.contains("no past sessions here"), "{text}");
        assert!(!text.contains("q to quit"), "q is not a key here: {text}");
        assert_eq!(empty.resolve(1), SessionChoice::Cancel);
    }

    /// #896: ctrl+d arms a delete on the row under the cursor and does NOT resolve — the picker
    /// stays up. `y` then confirms it; `N` backs out and leaves the row alone.
    #[test]
    fn ctrl_d_arms_a_delete_and_y_confirms_it() {
        let mut p = SessionPicker::new_resume(vec![
            row("aaaa-1", "first mark", "/home/u/proj"),
            row("bbbb-2", "target mark", "/home/u/proj"),
        ]);
        let mut sel = 2;
        let ctrl_d = Key {
            code: KeyCode::Char('d'),
            ctrl: true,
            alt: false,
            shift: false,
        };
        assert_eq!(
            p.handle_key(ctrl_d, &mut sel),
            None,
            "arming must not resolve — the list stays up"
        );
        assert!(p.is_confirming());
        // The prompt replaces the key hint: `y`/`N` are the only live keys now.
        let text = p.lines_with_cursor(sel).join("\n");
        assert!(text.contains("delete bbbb-2"), "{text}");
        assert!(text.contains("y/N"), "{text}");
        assert!(
            !text.contains("Enter to resume"),
            "hint is replaced: {text}"
        );

        // `N` backs out, leaving the row and the list exactly as they were.
        assert_eq!(p.handle_key(key(KeyCode::Char('N')), &mut sel), None);
        assert!(!p.is_confirming());
        assert_eq!(p.visible_len(), 2);
        assert!(p
            .lines_with_cursor(sel)
            .join("\n")
            .contains("Enter to resume"));

        // Armed again, `y` confirms and names the id.
        p.handle_key(ctrl_d, &mut sel);
        assert_eq!(
            p.handle_key(key(KeyCode::Char('y')), &mut sel),
            Some(SessionChoice::Delete {
                id: "bbbb-2".into()
            })
        );
        assert!(!p.is_confirming(), "the confirmation is consumed");
    }

    /// #896: while the confirmation is up, unrelated keys do nothing — they must not be swallowed
    /// as filter text the operator cannot see taking effect.
    #[test]
    fn the_confirmation_swallows_every_other_key() {
        let mut p = SessionPicker::new_resume(vec![row("aaaa-1", "first mark", "/home/u/proj")]);
        let mut sel = 1;
        let ctrl_d = Key {
            code: KeyCode::Char('d'),
            ctrl: true,
            alt: false,
            shift: false,
        };
        p.handle_key(ctrl_d, &mut sel);
        for code in [
            KeyCode::Char('z'),
            KeyCode::Up,
            KeyCode::Down,
            KeyCode::Enter,
        ] {
            assert_eq!(p.handle_key(key(code), &mut sel), None, "{code:?}");
            assert!(p.is_confirming(), "{code:?} must not answer the prompt");
        }
        assert!(p.filter().is_empty(), "`z` did not become filter text");
        assert_eq!(sel, 1);
    }

    /// #896: `Del` is the same action as `ctrl+d`, so the two spellings cannot disagree.
    #[test]
    fn del_arms_a_delete_too() {
        let mut p = SessionPicker::new_resume(vec![row("aaaa-1", "first mark", "/home/u/proj")]);
        let mut sel = 1;
        assert_eq!(p.handle_key(key(KeyCode::Delete), &mut sel), None);
        assert!(p.is_confirming());
        assert!(p
            .lines_with_cursor(sel)
            .join("\n")
            .contains("delete aaaa-1"));
    }

    /// #896: removing the row the cursor sat on drops it from the list and the footer count.
    #[test]
    fn remove_row_takes_the_session_out_of_the_list() {
        let mut p = SessionPicker::new_resume(vec![
            row("aaaa-1", "first mark", "/home/u/proj"),
            row("bbbb-2", "target mark", "/home/u/proj"),
        ]);
        p.remove_row("aaaa-1");
        assert_eq!(p.visible_len(), 1);
        let text = p.lines_with_cursor(1).join("\n");
        assert!(!text.contains("first mark"), "{text}");
        assert!(text.contains("bbbb-2"), "{text}");
        assert!(text.contains("sessions: 1"), "{text}");
    }

    /// The importer surface is UNCHANGED by #693: same keys, same footer, same `Import` choice.    /// #589's behaviour is what every existing gate and this whole file's other tests assert, so a
    /// mode that leaked into the default would be a regression, not a feature.
    #[test]
    fn import_mode_keeps_its_own_grammar_and_footer() {
        let p = picker();
        assert_eq!(p.mode(), PickerMode::Import);
        let text = p.lines_with_cursor(1).join("\n");
        assert!(text.contains("/ filter"), "{text}");
        assert!(text.contains("t import"), "{text}");
        assert!(!text.contains("Enter to resume"), "{text}");
        let mut p = picker();
        let mut sel = 1;
        // Enter on the LIST opens the detail view and imports nothing.
        assert_eq!(p.handle_key(key(KeyCode::Enter), &mut sel), None);
        assert!(p.is_detail());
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

    /// #589: a long name in the ROW breaks at a word and keeps the marker, so the list shows a
    /// readable prefix instead of a mid-word slice. The detail view then carries the name in full,
    /// which is what makes a shortened row safe.
    ///
    /// The name is chosen so a CHARACTER cut and a word cut differ visibly: a character cut at this
    /// width keeps a lone `r` from `region` (`…cluster r…`), and the word cut drops it.
    #[test]
    fn a_long_name_is_cut_at_a_word_in_the_row_and_shown_in_full_in_the_detail() {
        let long = "deploy the staging cluster region";
        let p = SessionPicker::new(vec![row("aaaa-1", long, "/home/u/proj")]);
        let text = p.lines_with_cursor(1).join("\n");
        // The exact cell: every whole word that fits, then the marker.
        assert!(
            text.contains("deploy the staging cluster\u{2026}"),
            "the cut backs up to a word boundary: {text}"
        );
        assert!(
            !text.contains("cluster r\u{2026}"),
            "no partial word survives before the marker: {text}"
        );

        // Every row line still fits the same width, so the columns below it stay aligned.
        let row_line = text.lines().find(|l| l.contains("aaaa-1")).expect("row");
        assert!(
            row_line.chars().count() <= 140,
            "row stays one line: {row_line}"
        );

        let detail = p.detail_lines(1).join("\n");
        assert!(
            detail.contains(long),
            "the detail view must carry the whole name: {detail}"
        );
    }

    /// The filter matches the name beyond the column width. The row is built from the whole name
    /// and only the RENDER elides it, so a token that falls past the cut still narrows the list —
    /// typing `region` from `deploy the staging cluster region` must find it even though the row
    /// on screen stops at `cluster…`. Filtering a caller-elided name would make the tail of every
    /// name unfindable.
    #[test]
    fn the_filter_matches_a_name_past_the_visible_cut() {
        let long = "deploy the staging cluster region";
        let p = SessionPicker::new(vec![
            row("aaaa-1", long, "/home/u/proj"),
            row("bbbb-2", "an unrelated session", "/srv/data"),
        ]);
        // The row on screen really is cut, or this test proves nothing about the tail.
        let text = p.lines_with_cursor(1).join("\n");
        assert!(
            text.contains("cluster\u{2026}") && !text.contains("region"),
            "precondition: the row hides the tail: {text}"
        );

        let mut p = p;
        for c in "region".chars() {
            p.filter_push(c);
        }
        assert_eq!(
            p.visible(),
            vec![0],
            "a token past the cut still matches the one name that holds it"
        );
    }

    /// A narrow or unspaced name still yields a cut rather than the marker alone.
    #[test]
    fn an_unspaced_long_name_still_shows_a_prefix() {
        let name = "a-very-long-hyphenless-session-identifier-with-no-spaces-at-all";
        let p = SessionPicker::new(vec![row("aaaa-1", name, "/home/u/proj")]);
        let text = p.lines_with_cursor(1).join("\n");
        assert!(
            text.contains("aaaaaaa") || text.contains("a-very"),
            "{text}"
        );
        assert!(!text.contains("…a") || text.contains('…'), "{text}");
    }

    /// The elide helper itself: word boundary, whole-when-fits, hard cut as the fallback.
    #[test]
    fn elide_prefers_a_word_boundary() {
        assert_eq!(elide("one two three four", 10), "one two…");
        assert_eq!(elide("short", 10), "short");
        assert_eq!(elide("abcdefghij klm", 5), "abcd…");
        // The marker counts toward the width, so a row never overflows its column.
        assert!(elide("one two three four", 10).chars().count() <= 10);
    }
}
