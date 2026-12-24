//! The `/agents`, `/skills`, `/tools` and `/mcp` overlay menu (#847) — ONE full-screen surface.
//!
//! Before this, `/agents` and `/skills` welded a run-on block into the transcript (#796), `/tools`
//! did not exist at all, and `/mcp` had no in-session surface: an MCP server that died or served a
//! stale build (Squire after a new release) could only be restarted by leaving the session. Each is
//! a *listing to skim and act on*, not a paragraph to keep, so it opens over the transcript and
//! writes nothing into the conversation.
//!
//! ## The shape is the operator's, not a modern dialog
//!
//! The design constraint on #847 (2026-12-07) is explicit: this must read as a BitchX window or
//! `/list` output, not a chat-app card. So there is no rounded border and no wasted row —
//!
//! * a titled frame with the `-!-` header idiom the rest of the TUI already speaks;
//! * dense rows of ALIGNED columns, each sized to its own widest cell so the table stays a table at
//!   any width. #902 dropped the `|` separators and the `----+----` rule for the house picker look:
//!   the columns are held apart by spacing, the name carries the theme's primary colour and the
//!   description is dimmed, so the grid reads without an ASCII frame around it;
//! * a `JACK` bar mark in the header (the underlined block, not a second `JACK` word);
//! * a status line at the bottom carrying the key hints, and a one-line count summary beside the
//!   title.
//!
//! ## The tabs are data, the module is presentation
//!
//! A tab is a [`Tab`]; its rows are [`MenuRow`]s **passed in** (jack-cli resolves them from the same
//! discovery the CLI runs, so the menu cannot invent an agent or withhold a skill). Each row
//! carries a [`RowAction`] naming what Enter does, so the menu never offers an action the driver
//! will not perform.
//!
//! The MCP tab is the one that acts: Reconnect re-spawns a server, Disable hides one for the
//! session. Both hand the row back and the driver does the work — the same division as the
//! `/model` picker (`crate::model_picker`).

use crate::irc;

/// The gap between table columns (#902).
///
/// Two spaces, not the ` | ` an IRC list used: the columns are already sized to their own widest
/// cell, so the alignment alone holds them apart and the row loses three cells of ASCII per column
/// for the pane to spend on the description.
const COLUMN_GAP: &str = "  ";

/// The tabs, in the order the header prints them and the left/right keys cycle them.
///
/// `/agents`, `/skills`, `/tools` and `/mcp` each open their own tab directly, so the positional
/// order here is presentation only — it is not an index a caller may rely on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tab {
    /// Sub-agents this session can spawn.
    Agents,
    /// Skills it loads.
    Skills,
    /// Tools the model may call.
    Tools,
    /// MCP servers, with the reconnect/disable actions.
    Mcp,
    /// Plugins the session loaded or could load (#358), with where each came from.
    Plugins,
}

impl Tab {
    /// Every tab in display order — the source of truth for the header, the key cycle, and the
    /// slash command that opens it.
    pub const ALL: [Tab; 5] = [Tab::Agents, Tab::Skills, Tab::Tools, Tab::Mcp, Tab::Plugins];

    /// The tab's own heading, lowercase (the listing voice already used by `assets::Kind`).
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Tab::Agents => "agents",
            Tab::Skills => "skills",
            Tab::Tools => "tools",
            Tab::Mcp => "mcp",
            Tab::Plugins => "plugins",
        }
    }

    /// The tab the slash command `word` opens, if it names one.
    #[must_use]
    pub fn from_command(word: &str) -> Option<Tab> {
        Tab::ALL.into_iter().find(|tab| tab.title() == word)
    }

    /// The next tab, wrapping — right/Tab.
    #[must_use]
    pub fn next(self) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Tab::ALL[(i + 1) % Tab::ALL.len()]
    }

    /// The previous tab, wrapping — left/back-Tab.
    #[must_use]
    pub fn prev(self) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Tab::ALL[(i + Tab::ALL.len() - 1) % Tab::ALL.len()]
    }

    /// Whether this tab acts on a row (only MCP does).
    #[must_use]
    pub fn acts(self) -> bool {
        self == Tab::Mcp
    }

    /// The column headings for this tab.
    ///
    /// The columns are the reason the tab is a table rather than a sentence: `What it's for` says
    /// why a row should be picked, and `Source` says where it came from — the two facts a
    /// run-on listing buried.
    #[must_use]
    pub fn columns(self) -> &'static [&'static str] {
        match self {
            Tab::Agents => &["Name", "Source", "What it's for", "Tools", "Model"],
            Tab::Skills => &["Name", "Source", "Use it when…", "Shadowed by"],
            Tab::Tools => &["Name", "From", "What it does", "Loaded"],
            Tab::Mcp => &["Server", "Status", "Tools", "Version", "Last error"],
            Tab::Plugins => &["Plugin", "Source", "Version", "State", "Brings"],
        }
    }

    /// The index of this tab's source column, when it has one that a group heading can replace.
    ///
    /// Only the two listing tabs group; `tools` and `mcp` do not, so their source-ish column
    /// (`From`, `Server`) stays in the grid.
    #[must_use]
    pub fn source_column(self) -> Option<usize> {
        match self {
            Tab::Agents | Tab::Skills => Some(1),
            Tab::Tools | Tab::Mcp | Tab::Plugins => None,
        }
    }

    /// The index of this tab's descriptive column — the only one the width budget may squeeze.
    ///
    /// Shrinking the last column instead would squeeze `Model` (always empty on this listing) to
    /// one cell and leave the description too wide, which is what pushed a long `What it's for`
    /// past the pane on a narrow terminal.
    #[must_use]
    pub fn flexible_column(self) -> usize {
        match self {
            Tab::Agents | Tab::Skills | Tab::Tools => 2,
            Tab::Mcp => 4,
            Tab::Plugins => 4,
        }
    }

    /// The status-line hints for this tab. The MCP tab's extra chords are the reason it is a
    /// separate string: every hint must be a key that does something on THIS tab.
    #[must_use]
    pub fn hints(self) -> &'static str {
        if self.acts() {
            "↑↓ select · Enter details · r reconnect · x disable · l log · / filter · ←→ tabs · Esc close"
        } else {
            "↑↓ select · Enter details · / filter · ←→ tabs · Esc close"
        }
    }
}

/// What a rendered line of the menu *is*, so the drawing edge knows how to colour it.
///
/// This module is compiled with and without the `tui` feature and names no terminal type, so it
/// cannot return a styled string. Each line carries a role instead and the renderer
/// (`tui::render_menu_overlay`) maps the role to a theme [`Token`]. Before #902 the list was plain
/// ASCII — `|` between cells and a `----+----` rule — which is the one surface in Jack that looked
/// like a different application.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuRole {
    /// The `-!-` header line.
    Header,
    /// The tab bar.
    Tabs,
    /// A group heading (`plugin:squire (2):`).
    Group,
    /// The headings row of the table.
    Headings,
    /// An ordinary, unselected row.
    Row,
    /// The row under the cursor.
    Selected,
    /// A row's name cell — the loudest part of the row.
    Name,
    /// The name cell of the row under the cursor.
    SelectedName,
    /// A dimmed descriptive cell.
    Detail,
    /// The key-hint status line.
    Hints,
    /// A blank spacer row.
    Blank,
}

/// One rendered line of the menu: its text and what it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuLine {
    /// The line's text, already width-fitted.
    pub text: String,
    /// What the line is, for the drawing edge.
    pub role: MenuRole,
    /// For a table row: the byte offset in [`Self::text`] where the NAME run ends and the dimmed
    /// remainder begins. `0` means the whole line is one role.
    ///
    /// The name is what the eye scans for, so it is painted with the loud token while the
    /// description behind it recedes — the split is computed here, where the column widths are
    /// known, rather than re-derived by the renderer.
    pub name_len: usize,
}

/// What Enter (or an acting key) does with a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowAction {
    /// Open the row's detail: full description, path, source.
    Details,
    /// Re-spawn this MCP server (new process, tools reloaded in place).
    Reconnect,
    /// Hide this server for the rest of the session.
    Disable,
    /// Show a disabled server again.
    Enable,
    /// Show this server's log tail.
    Log,
}

/// One row of a tab.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MenuRow {
    /// The tab's first column.
    pub name: String,
    /// The remaining columns, in the tab's `columns()` order after the first.
    pub cells: Vec<String>,
    /// The full text Enter shows — never truncated, unlike the row cells.
    pub detail: String,
    /// What Enter does here.
    pub action: RowAction,
    /// The source heading this row is listed under, when the tab groups by source (#796).
    ///
    /// A grouped table drops its `Source` column and prints this once above the group instead, so
    /// 22 rows of one plugin do not each repeat `plugin:<project>` — which is also what lets the
    /// NAME column carry the short name rather than the qualified one.
    pub group: Option<String>,
}

impl MenuRow {
    /// Build a row from its cells and detail (Enter's default action is `Details`).
    #[must_use]
    pub fn new(name: impl Into<String>, cells: Vec<String>, detail: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            cells,
            detail: detail.into(),
            action: RowAction::Details,
            group: None,
        }
    }

    /// Set the row's action (builder, so a row reads as one expression at the call site).
    #[must_use]
    pub fn acting(mut self, action: RowAction) -> Self {
        self.action = action;
        self
    }

    /// List this row under `group` (builder). See [`MenuRow::group`].
    #[must_use]
    pub fn in_group(mut self, group: impl Into<String>) -> Self {
        self.group = Some(group.into());
        self
    }

    /// Every cell of the row, name first — the order the table draws.
    #[must_use]
    fn all_cells(&self) -> Vec<&str> {
        std::iter::once(self.name.as_str())
            .chain(self.cells.iter().map(String::as_str))
            .collect()
    }
}

/// What the driver must do after a key on the open menu.
///
/// The menu holds rows but performs nothing: reconnecting is a process, disabling is a session
/// fact, so each resolved key names the work and returns.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MenuAction {
    /// Close the menu; nothing else to do.
    Close,
    /// Switch to `tab` — the driver supplies that tab's fresh rows.
    TabOpen(Tab),
    /// Show `row`'s detail (already open inside the menu — informational).
    Detail,
    /// Act on the current row of the MCP tab.
    Act {
        /// What to do with it.
        action: RowAction,
        /// The server name the action targets.
        server: String,
    },
}

/// The menu's whole state: the open tab, its rows, the cursor and the filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetMenu {
    tab: Tab,
    rows: Vec<MenuRow>,
    selected: usize,
    filter: String,
    /// The row whose detail panel is open (the grid index into the FILTERED rows).
    detail: Option<usize>,
}

impl AssetMenu {
    /// Open `menu` on `tab` with `rows`.
    #[must_use]
    pub fn new(tab: Tab, rows: Vec<MenuRow>) -> Self {
        Self {
            tab,
            rows,
            selected: 0,
            filter: String::new(),
            detail: None,
        }
    }

    /// The open tab.
    #[must_use]
    pub fn tab(&self) -> Tab {
        self.tab
    }

    /// The cursor, as an index into the FILTERED rows.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The filter text (empty when unfiltered).
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether a row's detail is open.
    #[must_use]
    pub fn detail_open(&self) -> bool {
        self.detail.is_some()
    }

    /// The rows matching the filter, case-insensitively, in their original order.
    ///
    /// The filter matches any cell, so `/squire` finds a tool by its server and `/slow` finds one by
    /// its description — not only by name.
    #[must_use]
    pub fn visible(&self) -> Vec<&MenuRow> {
        if self.filter.is_empty() {
            return self.rows.iter().collect();
        }
        let needle = self.filter.to_lowercase();
        self.rows
            .iter()
            .filter(|row| {
                row.all_cells()
                    .iter()
                    .any(|cell| cell.to_lowercase().contains(&needle))
            })
            .collect()
    }

    /// The row under the cursor.
    #[must_use]
    pub fn current(&self) -> Option<&MenuRow> {
        self.visible().get(self.selected).copied()
    }

    /// Switch tab, keeping each tab's own list. A tab switch drops the filter and the detail —
    /// both are about the rows you were looking at, and carrying them across would show a filtered
    /// tab with no visible cause.
    pub fn set_tab(&mut self, tab: Tab, rows: Vec<MenuRow>) {
        self.tab = tab;
        self.rows = rows;
        self.selected = 0;
        self.filter.clear();
        self.detail = None;
    }

    /// Move the cursor by `delta`, clamped to the visible rows.
    pub fn move_cursor(&mut self, delta: i32) {
        let n = self.visible().len();
        if n == 0 {
            self.selected = 0;
            return;
        }
        self.selected = (self.selected as i32 + delta).clamp(0, n as i32 - 1) as usize;
    }

    /// Append to the filter and re-clamp the cursor onto whatever still matches.
    ///
    /// The case the clamp exists for: a filter that narrows the list under a cursor left past the
    /// new end would make Enter act on nothing.
    pub fn push_filter(&mut self, c: char) {
        self.filter.push(c);
        self.clamp_to_visible();
    }

    /// Drop the filter's last character (backspace).
    pub fn pop_filter(&mut self) {
        self.filter.pop();
        self.clamp_to_visible();
    }

    /// Clear the filter.
    pub fn clear_filter(&mut self) {
        self.filter.clear();
        self.clamp_to_visible();
    }

    /// Keep the cursor inside the visible rows.
    fn clamp_to_visible(&mut self) {
        let n = self.visible().len();
        self.selected = self.selected.min(n.saturating_sub(1));
    }

    /// Open the current row's detail.
    pub fn open_detail(&mut self) {
        if self.current().is_some() {
            self.detail = Some(self.selected);
        }
    }

    /// Close the detail, back to the table.
    pub fn close_detail(&mut self) {
        self.detail = None;
    }

    /// The summary line beside the title: `agents: 6 · skills: 5 · tools: 41 · mcp: 2`.
    ///
    /// Built from the per-tab counts the driver supplies, because this module holds only the open
    /// tab's rows — a summary counted from `self` would report the other three tabs as zero.
    ///
    /// #739: the shape is `kind: n`, not `n kind`. The `kind:` token is what the text listing's own
    /// census uses (`assets::summary_line`, `skills: 5 total (built-in 4 · user 1)`) and what a
    /// reader — and the in-session gates — scan for, so the tabbed header keeps that shape rather
    /// than inventing a second one.
    #[must_use]
    pub fn summary(counts: &[(Tab, usize)]) -> String {
        counts
            .iter()
            .map(|(tab, n)| format!("{}: {n}", tab.title()))
            .collect::<Vec<_>>()
            .join(" \u{b7} ")
    }

    /// The frame's lines: header, tab bar, table (or detail), then the status line.
    ///
    /// `width` is the pane's; every cell is truncated to fit rather than wrapped, because a wrapped
    /// row would break the column alignment that makes this a table.
    #[must_use]
    pub fn lines(&self, width: usize, counts: &[(Tab, usize)]) -> Vec<MenuLine> {
        let mut out = vec![
            MenuLine {
                text: self.header(width, counts),
                role: MenuRole::Header,
                name_len: 0,
            },
            MenuLine {
                text: self.tab_bar(),
                role: MenuRole::Tabs,
                name_len: 0,
            },
            MenuLine {
                text: String::new(),
                role: MenuRole::Blank,
                name_len: 0,
            },
        ];
        match self.detail {
            Some(index) => out.extend(self.detail_lines(width, index)),
            None => out.extend(self.table(width)),
        }
        out.push(MenuLine {
            text: String::new(),
            role: MenuRole::Blank,
            name_len: 0,
        });
        out.push(MenuLine {
            text: self.status_line(width),
            role: MenuRole::Hints,
            name_len: 0,
        });
        out
    }

    /// The `-!-` header: the bar mark, the title and the count summary.
    ///
    /// The mark is drawn only where the pane can hold it beside the title; below that the title
    /// stands alone rather than being pushed off the frame. The title is the TAB alone — it used to
    /// carry a second `JACK`, which put the word twice on one line beside the mark's own `JACK`.
    fn header(&self, width: usize, counts: &[(Tab, usize)]) -> String {
        let title = self.tab.title().to_string();
        let fitted = irc::fit_wordmark(width);
        let summary = AssetMenu::summary(counts);
        match fitted {
            Some(mark) => format!("-!- {mark}  {title}  {summary}"),
            None => format!("-!- {title}  {summary}"),
        }
    }

    /// The tab bar: every tab, the open one marked, the rest dim.
    ///
    /// Marked with brackets rather than colour alone, so the open tab is legible on a mono terminal
    /// and in a snapshot.
    fn tab_bar(&self) -> String {
        Tab::ALL
            .iter()
            .map(|tab| {
                if *tab == self.tab {
                    format!(" [{}] ", tab.title())
                } else {
                    format!("  {}  ", tab.title())
                }
            })
            .collect()
    }

    /// The table: a headings row, then the rows — under a source heading when the tab groups
    /// (#796).
    ///
    /// The columns are sized to their own widest cell across headings AND rows, so they stay
    /// aligned. #902 dropped the `|` separators and the `----+----` rule: the columns are held
    /// apart by two spaces and the grid is read from the alignment itself, which is what every
    /// other Jack picker does.
    fn table(&self, width: usize) -> Vec<MenuLine> {
        let visible = self.visible();
        // A grouped tab prints its source as a heading once per group, so the `Source` column is
        // dropped from the grid — otherwise all 22 rows of one plugin repeat `plugin:<project>`
        // and push the name and the description off a narrow pane.
        let grouped = visible.iter().any(|row| row.group.is_some());
        let hidden = if grouped {
            self.tab.source_column()
        } else {
            None
        };
        // A column with no cell anywhere (Agents' `Tools`/`Model`, an unfilled `Shadowed by`) is
        // dropped too: its heading is a fact the listing does not have, it takes width from the
        // description, and it leaves every row trailing aligned blanks. With no rows there is
        // nothing to measure, so the tab's own column count is kept.
        let kept: Vec<usize> = (0..self.tab.columns().len())
            .filter(|i| Some(*i) != hidden)
            .filter(|i| {
                visible.is_empty()
                    || *i == 0
                    || visible
                        .iter()
                        .any(|row| !row.all_cells().get(*i).copied().unwrap_or("").is_empty())
            })
            .collect();
        let headings: Vec<String> = kept
            .iter()
            .map(|i| self.tab.columns()[*i].to_string())
            .collect();
        // Widest cell per drawn column, over the heading and every visible row.
        let mut widths: Vec<usize> = headings.iter().map(|h| h.chars().count()).collect();
        for row in &visible {
            let cells = row.all_cells();
            for (drawn, col) in kept.iter().enumerate() {
                if let Some(w) = widths.get_mut(drawn) {
                    *w = (*w).max(cells.get(*col).map_or(0, |c| c.chars().count()));
                }
            }
        }
        // The flexible column is named in SOURCE indices; translate it to the drawn one, and drop
        // it if the group heading removed that column.
        let flexible = kept
            .iter()
            .position(|col| *col == self.tab.flexible_column());
        shrink_to_fit(&mut widths, width, flexible);

        // The gutter is two cells and every gap between columns is two more, so the headings row
        // is laid out to the same budget as the rows below it.
        let headings_line = join_cells(&headings, &widths);
        let mut out = vec![MenuLine {
            text: headings_line,
            role: MenuRole::Headings,
            name_len: 0,
        }];
        if visible.is_empty() {
            out.push(MenuLine {
                text: if self.filter.is_empty() {
                    format!("  nothing to list under {}", self.tab.title())
                } else {
                    format!("  no {} match {:?}", self.tab.title(), self.filter)
                },
                role: MenuRole::Detail,
                name_len: 0,
            });
            return out;
        }
        let mut current: Option<&str> = None;
        for (i, row) in visible.iter().enumerate() {
            // The heading is a row of its own, above its members, and carries the count — the same
            // `source (n):` census the text listing prints (assets::render), so a group reads the
            // same on both surfaces.
            if let Some(group) = row.group.as_deref() {
                if current != Some(group) {
                    if current.is_some() {
                        out.push(MenuLine {
                            text: String::new(),
                            role: MenuRole::Blank,
                            name_len: 0,
                        });
                    }
                    let n = visible
                        .iter()
                        .filter(|r| r.group.as_deref() == Some(group))
                        .count();
                    out.push(MenuLine {
                        text: truncate(&format!("  {group} ({n}):"), width),
                        role: MenuRole::Group,
                        name_len: 0,
                    });
                    current = Some(group);
                }
            }
            let cells = row.all_cells();
            let drawn: Vec<String> = kept
                .iter()
                .enumerate()
                .map(|(col, source)| {
                    let budget = widths.get(col).copied().unwrap_or(0);
                    truncate(cells.get(*source).copied().unwrap_or_default(), budget)
                })
                .collect();
            let line = join_cells(&drawn, &widths);
            // The cursor is the `>` in the left gutter — no box around it. The row is one line but
            // is painted in two runs (the NAME loud, everything behind it dim), so it carries the
            // name's end offset and a role pair rather than one role for the whole line.
            let selected = i == self.selected;
            let gutter = if selected { "> " } else { "  " };
            out.push(MenuLine {
                text: format!("{gutter}{line}"),
                role: if selected {
                    MenuRole::Selected
                } else {
                    MenuRole::Row
                },
                name_len: gutter.len() + drawn.first().map_or(0, |n| n.len()),
            });
        }
        out
    }

    /// One row's detail: the name, every column by name, and the untruncated detail text.
    fn detail_lines(&self, width: usize, index: usize) -> Vec<MenuLine> {
        let detail = |text: String| MenuLine {
            text,
            role: MenuRole::Detail,
            name_len: 0,
        };
        let Some(row) = self.visible().get(index).copied() else {
            return vec![detail("  the row went away".to_string())];
        };
        let mut out = vec![MenuLine {
            text: format!("  {}", truncate(&row.name, width.saturating_sub(3))),
            role: MenuRole::Selected,
            name_len: 0,
        }];
        for (heading, cell) in self.tab.columns().iter().skip(1).zip(row.cells.iter()) {
            if cell.is_empty() {
                continue;
            }
            // #879: sanitised and fitted — a detail cell is raw row text and an unbounded line
            // would overrun the pane (the table path is fitted, this one was not).
            out.push(detail(format!(
                "  {heading}: {}",
                truncate(cell, width.saturating_sub(4))
            )));
        }
        out.push(detail(String::new()));
        for line in row.detail.lines() {
            out.push(detail(format!(
                "  {}",
                truncate(line, width.saturating_sub(3))
            )));
        }
        out.push(detail(String::new()));
        out.push(detail("  Esc back".to_string()));
        out
    }

    /// The status line: the filter prompt when filtering, the key hints otherwise, and the
    /// prevent-the-obvious cases.
    fn status_line(&self, width: usize) -> String {
        if self.visible().is_empty() {
            return format!(
                "  no match \u{b7} Backspace clears{}",
                if self.filter.is_empty() {
                    String::new()
                } else {
                    ", Esc closes".to_string()
                }
            );
        }
        let hints = self.tab.hints();
        if self.filter.is_empty() {
            hints.to_string()
        } else {
            truncate(&format!("filter: {} \u{2502} {hints}", self.filter), width)
        }
    }
    /// Apply one keystroke, returning the [`MenuAction`] the driver must perform.
    ///
    /// `None` means the key only moved the cursor or typed into the filter. The grammar lives here
    /// (not in the UI) so it is unit-tested without a terminal — the same split the session picker
    /// makes for the same reason.
    ///
    /// Esc unwinds one layer at a time (detail → filter → close) so it is never a surprise: the
    /// first Esc out of a detail returns you to the table, not to the transcript.
    pub fn handle_key(&mut self, key: crate::Key) -> Option<MenuAction> {
        use crate::KeyCode;
        match key.code {
            KeyCode::Esc => {
                if self.detail.is_some() {
                    self.close_detail();
                    None
                } else if !self.filter.is_empty() {
                    self.clear_filter();
                    None
                } else {
                    Some(MenuAction::Close)
                }
            }
            KeyCode::Enter => {
                if self.tab.acts() {
                    let row = self.current()?;
                    Some(MenuAction::Act {
                        action: row.action,
                        server: row.name.clone(),
                    })
                } else {
                    self.open_detail();
                    Some(MenuAction::Detail)
                }
            }
            KeyCode::Up => {
                self.move_cursor(-1);
                None
            }
            KeyCode::Down => {
                self.move_cursor(1);
                None
            }
            KeyCode::Left => Some(MenuAction::TabOpen(self.tab.prev())),
            KeyCode::Right | KeyCode::Tab if !key.shift => {
                Some(MenuAction::TabOpen(self.tab.next()))
            }
            KeyCode::Tab => Some(MenuAction::TabOpen(self.tab.prev())),
            KeyCode::Backspace => {
                self.pop_filter();
                None
            }
            // `j`/`k` are the vi motions the session picker also honours; the MCP chords follow.
            KeyCode::Char('j') if self.filter.is_empty() => {
                self.move_cursor(1);
                None
            }
            KeyCode::Char('k') if self.filter.is_empty() => {
                self.move_cursor(-1);
                None
            }
            KeyCode::Char(c) if self.tab.acts() => self.act_chord(c).or_else(|| {
                self.push_filter(c);
                None
            }),
            KeyCode::Char(c) => {
                self.push_filter(c);
                None
            }
            _ => None,
        }
    }

    /// The MCP tab's single-letter chords. Only a row is in scope, so an empty tab falls through to
    /// the filter rather than acting on nothing.
    fn act_chord(&mut self, c: char) -> Option<MenuAction> {
        let action = match c {
            'r' => RowAction::Reconnect,
            'x' => match self.current()?.action {
                // `x` toggles: the row already says which way.
                RowAction::Enable | RowAction::Disable => self.current()?.action,
                _ => return None,
            },
            'l' => RowAction::Log,
            _ => return None,
        };
        let server = self.current()?.name.clone();
        Some(MenuAction::Act { action, server })
    }
}

/// Drop terminal control sequences, payload and all — **#879 F1/F3/F6 (second layer)**.
///
/// This is a deliberate second copy of `jack_skills::strip_control_sequences`
/// (`crates/jack-skills/src/lib.rs`): `jack-tui` has no dependency on `jack-skills`, so sharing the
/// scanner would be a new crate edge. The two must consume the same sequences — the ingestion copy
/// keeps `\n` (a stored description may span lines) and this one drops it (a cell cannot show it),
/// which is the only intended difference. If you teach one a new introducer, teach the other, and
/// extend both `stripper_parity_fixtures` tests.
///
/// An asset row can carry text an agent wrote (a skill's name, a `commands/*.md` description), and
/// a terminal paints a cell's symbol verbatim: an OSC 52 left in the row rewrites the operator's
/// clipboard the instant the row is merely highlighted. The loaders strip on the way in (#879 F6);
/// this is the draw-site layer, and it consumes the WHOLE sequence so the payload cannot survive as
/// printable text and push the real words out of the cell (F3).
///
/// **#881 G2: the ONE scanner in this crate.** `tui::sanitize_output_line` delegates here instead of
/// hand-writing a second `skip`/loop pair. It lives in this module because `asset_menu` is not
/// feature-gated while `tui` is, so one body serves both and there is no copy to drift.
pub(crate) fn sanitize(text: &str) -> String {
    /// Consume one escape sequence's body, leaving the iterator just past its end.
    fn skip(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
        match chars.next() {
            Some('[') => {
                // CSI: parameter/intermediate bytes, then one final byte.
                while let Some(&c) = chars.peek() {
                    chars.next();
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') | Some('P') | Some('_') | Some('^') | Some('X') => {
                // String-control sequence: ends at BEL or ST (`ESC \`), else at the end of the text.
                while let Some(c) = chars.next() {
                    if c == '\u{07}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) | None => {}
        }
    }

    if !text.chars().any(|c| c == '\u{1b}' || c.is_control()) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            skip(&mut chars);
            continue;
        }
        if ch == '\t' {
            out.push('\t');
            continue;
        }
        if ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    out
}

/// Truncate `text` to `width` cells with an ellipsis; a zero budget stays empty.
///
/// The text is sanitised FIRST (#879) so the width measured is the width of what is drawn — a
/// sequence counted as printable would cut the cell short of the words behind it.
fn truncate(text: &str, width: usize) -> String {
    let text = sanitize(text);
    if text.chars().count() <= width {
        return text;
    }
    if width == 0 {
        return String::new();
    }
    let kept: String = text.chars().take(width - 1).collect();
    format!("{kept}\u{2026}")
}

/// Shrink the column widths until the joined row fits `width` (minus the two-cell gutter).
///
/// `flexible` is the descriptive column — the only one that may be squeezed. The identifying
/// columns keep their width even in a narrow pane, so a truncated cell is always the long prose
/// rather than a name, and a row is never cut mid-name. When `flexible` runs out the remaining
/// columns give way from the last, and a column never shrinks below one cell, so the columns stay
/// distinguishable.
fn shrink_to_fit(widths: &mut [usize], width: usize, flexible: Option<usize>) {
    let budget = width.saturating_sub(2);
    // The two-space gap between columns (there is no ` | ` rule since #902).
    let fixed = widths.len().saturating_sub(1) * COLUMN_GAP.len();
    let mut total: usize = widths.iter().sum::<usize>() + fixed;
    if widths.is_empty() {
        return;
    }
    // The last column on a tab whose description is already last would otherwise be shrunk by the
    // fallback below before the prose is, so the flexible column is drained to its floor FIRST.
    let order = flexible
        .into_iter()
        .chain((0..widths.len()).rev())
        .collect::<Vec<_>>();
    for index in order {
        while total > budget && widths[index] > 1 {
            widths[index] -= 1;
            total -= 1;
        }
        if total <= budget {
            return;
        }
    }
}

/// Join cells into one row, padding each to its column width (the last is not padded).
fn join_cells(cells: &[String], widths: &[usize]) -> String {
    let mut out = String::new();
    for (i, cell) in cells.iter().enumerate() {
        let width = widths.get(i).copied().unwrap_or(0);
        if i > 0 {
            out.push_str(COLUMN_GAP);
        }
        out.push_str(cell);
        if i + 1 < cells.len() {
            let pad = width.saturating_sub(cell.chars().count());
            out.push_str(&" ".repeat(pad));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<MenuRow> {
        vec![
            MenuRow::new(
                "alpha",
                vec!["project".into(), "runs the alpha worker".into()],
                "alpha full description",
            ),
            MenuRow::new(
                "beta",
                vec!["plugin:squire".into(), "drives the beta browser".into()],
                "beta full description",
            ),
        ]
    }

    fn menu() -> AssetMenu {
        AssetMenu::new(Tab::Agents, rows())
    }

    #[test]
    fn the_header_carries_the_notice_mark_the_title_and_the_summary() {
        let m = menu();
        let h = m.header(200, &[(Tab::Agents, 6), (Tab::Mcp, 2)]);
        assert!(h.starts_with("-!- "), "the IRC notice mark: {h}");
        assert!(h.contains("JACK"), "the mark rides the header: {h}");
        assert!(h.contains("agents"), "{h}");
        assert!(h.contains("agents: 6"), "the summary counts: {h}");
    }

    #[test]
    fn the_title_says_jack_once() {
        // #902: the title used to read `JACK — agents` beside a bar mark that also says `JACK`, so
        // one header line carried the word twice.
        let m = menu();
        let h = m.header(200, &[(Tab::Agents, 2)]);
        assert_eq!(h.matches("JACK").count(), 1, "one JACK in the header: {h}");
        assert!(!h.contains('\u{2014}'), "no em dash title: {h}");
    }

    /// **#879 F1/F3** — the MENU is the surface the earlier fix missed: a skill's description is
    /// drawn on the row the operator merely highlights, so a raw OSC 52 there rewrites their
    /// clipboard with no keypress at all.
    ///
    /// Fails if the sequence reaches the painted line, and — F3 — if only its introducer is dropped
    /// and the payload survives as printable text to push the real words out of the cell.
    #[test]
    fn a_menu_row_strips_an_osc_and_its_payload_from_the_name_and_description() {
        let m = AssetMenu::new(
            Tab::Skills,
            vec![MenuRow::new(
                "de\x1b]52;c;Y29weQ==\x07mo",
                vec![
                    "project".into(),
                    "Ships \x1b[1;32mthe\x1b[0m build \x1b]0;title\x07now".into(),
                ],
                "detail",
            )],
        );
        // A wide pane: nothing is truncated, so the assertion is about the strip alone.
        let lines = m.lines(200, &[]);
        let painted = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !painted.contains('\u{1b}'),
            "no ESC may be drawn: {painted}"
        );
        assert!(
            painted.contains("demo"),
            "the name survives whole: {painted}"
        );
        assert!(
            painted.contains("Ships the build now"),
            "the description survives whole, payload and all gone: {painted}"
        );
        // The payload bytes must not linger as text (F3).
        assert!(
            !painted.contains("52;c;") && !painted.contains("Y29weQ=="),
            "the OSC payload is consumed, not printed: {painted}"
        );
    }

    /// **#881 G2 — must agree with `jack_skills::strip_control_sequences`.** The two scanners are copies
    /// and nothing else pins them together, so they are driven over the SAME fixture here and in that
    /// crate's `stripper_parity_fixtures` test. No fixture uses `\n`, the one intended difference
    /// (this copy drops it, the ingestion copy keeps it); every other row must match byte for byte.
    /// A new introducer taught to one copy and not the other fails one of the two tests.
    #[test]
    fn stripper_parity_fixtures() {
        // (input, expected) — mirror this table in crates/jack-skills/src/lib.rs.
        for (input, want) in [
            ("Ship it.", "Ship it."),
            ("a\x1b[1mb", "ab"),
            ("a\x1b[38;5;9mb", "ab"),
            ("a\x1b]52;c;SGk=\x07b", "ab"),
            ("a\x1b]0;t\x1b\\b", "ab"),
            ("a\x1bMb", "ab"),
            ("ab\x1b", "ab"),
            ("a\x1b]52;c;SGk=", "a"),
            ("a\u{7}\u{85}b\tc", "ab\tc"),
            ("", ""),
        ] {
            assert_eq!(sanitize(input), want, "fixture {input:?}");
        }
    }

    /// An ordinary string is untouched (so an unaffected row is byte-identical), and a tab is kept.
    #[test]
    fn sanitize_leaves_ordinary_text_alone_and_keeps_a_tab() {
        assert_eq!(sanitize("Ship it."), "Ship it.");
        assert_eq!(sanitize("a\tb"), "a\tb");
        assert_eq!(sanitize("a\x1b[1mb"), "ab");
        assert_eq!(sanitize("a\x1b]52;c;SGk=\x07b"), "ab");
        assert_eq!(sanitize("a\x1b]0;t\x1b\\b"), "ab");
    }

    #[test]
    fn a_narrow_pane_drops_the_mark_rather_than_the_title() {
        let m = menu();
        let h = m.header(10, &[(Tab::Agents, 2)]);
        assert!(h.starts_with("-!- "), "{h}");
        assert!(h.contains("agents"), "the title survives: {h}");
        // The title itself says "JACK", so the mark is identified by its own `░` glyph rather than
        // by the word — otherwise this passes whether the mark is there or not.
        assert!(!h.contains('\u{2591}'), "the mark is what gives way: {h}");
    }

    #[test]
    fn the_table_aligns_its_columns_without_pipes() {
        let m = menu();
        let lines = m.table(200);
        let headings = &lines[0].text;
        let first_row = &lines[1].text;
        assert!(headings.starts_with("Name"), "{headings}");
        assert!(headings.contains("What it's for"), "{headings}");
        // #902: no `|` and no dashed rule — the grid is held by alignment alone.
        assert!(
            !headings.contains('|'),
            "no pipes in the headings: {headings}"
        );
        assert!(
            !lines.iter().any(|l| l.text.contains("---")),
            "no dashed rule: {lines:?}"
        );
        // The column the description sits in starts at the same cell on the headings and the row.
        // A row carries a two-cell cursor gutter the headings do not, so it is measured past it.
        let col = headings.find("What it's for").unwrap();
        assert_eq!(
            &first_row[col + 2..col + 6],
            "runs",
            "the row lines up under it"
        );
    }

    #[test]
    fn every_row_of_a_tab_carries_its_full_column_count() {
        for tab in Tab::ALL {
            let m = AssetMenu::new(tab, Vec::new());
            let headings = m.table(200);
            // Headings are joined by a two-space gap and nothing else, so the count of drawn
            // columns is the number of separated runs — the same count the tab declares.
            let drawn = headings[0]
                .text
                .split("  ")
                .filter(|s| !s.is_empty())
                .count();
            assert_eq!(
                drawn,
                tab.columns().len(),
                "{} headings match its columns",
                tab.title()
            );
        }
    }

    #[test]
    fn the_name_cell_is_the_loud_run_and_the_rest_is_dim() {
        let m = menu();
        let lines = m.table(200);
        // The cursor starts on row 0, so `lines[1]` is the selected row; its gutter is part of the
        // loud run, which is why the run is checked for the NAME rather than for an exact prefix.
        let row = &lines[1];
        assert!(row.name_len > 0, "a row marks where its name ends");
        let (name, rest) = row.text.split_at(row.name_len);
        assert!(name.contains("alpha"), "the run is the name: {name:?}");
        assert!(!rest.is_empty(), "and the rest is behind it");
    }

    #[test]
    fn a_line_carries_the_role_the_renderer_paints_it_by() {
        let m = menu();
        assert_eq!(m.lines(80, &[])[0].role, MenuRole::Header);
        let table = m.table(80);
        assert_eq!(table[0].role, MenuRole::Headings, "headings are their own");
        // The cursor starts on row 0, so the FIRST row is the selected one and the second is not.
        assert_eq!(table[1].role, MenuRole::Selected, "the cursor row");
        assert_eq!(table[2].role, MenuRole::Row, "an unselected row");
        let mut m = menu();
        m.move_cursor(1);
        assert_eq!(m.table(80)[2].role, MenuRole::Selected, "the cursor moved");
    }

    #[test]
    fn the_cursor_is_a_gutter_mark_not_a_box() {
        let m = menu();
        let lines = m.table(200);
        assert!(
            lines[1].text.starts_with("> "),
            "row 0 carries the cursor: {:?}",
            lines[1].text
        );
        assert!(
            lines[2].text.starts_with("  "),
            "row 1 is unselected: {:?}",
            lines[2].text
        );
        // The cursor is a `>` in the gutter only — no box surrounds the row.
        assert!(!lines[1].text.contains('['), "no box: {:?}", lines[1].text);
    }

    #[test]
    fn the_cursor_clamps_instead_of_wrapping_past_the_ends() {
        let mut m = menu();
        m.move_cursor(-5);
        assert_eq!(m.selected(), 0);
        m.move_cursor(99);
        assert_eq!(m.selected(), 1, "clamped to the last row");
    }

    #[test]
    fn a_filter_matches_any_cell_not_only_the_name() {
        let m = AssetMenu {
            filter: "squire".into(),
            ..menu()
        };
        let visible = m.visible();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].name, "beta", "matched on the Source cell");
    }

    #[test]
    fn a_filter_that_excludes_the_cursor_re_clamps_it() {
        let mut m = menu();
        m.move_cursor(1);
        // Only row 0 matches, so a cursor left on 1 would act on nothing.
        for c in "alpha".chars() {
            m.push_filter(c);
        }
        assert_eq!(m.visible().len(), 1);
        assert_eq!(m.selected(), 0);
        assert_eq!(m.current().map(|r| r.name.as_str()), Some("alpha"));
    }

    #[test]
    fn backspace_widens_the_list_again() {
        let mut m = menu();
        for c in "zzz".chars() {
            m.push_filter(c);
        }
        assert!(m.visible().is_empty());
        for _ in 0..3 {
            m.pop_filter();
        }
        assert_eq!(m.visible().len(), 2);
    }

    #[test]
    fn an_empty_result_says_so_and_still_names_the_way_out() {
        let m = AssetMenu {
            filter: "nope".into(),
            ..menu()
        };
        let lines = m.table(80);
        assert!(
            lines[1].text.contains("no agents match"),
            "{}",
            lines[1].text
        );
        let status = m.status_line(80);
        assert!(status.contains("Backspace"), "{status}");
    }

    #[test]
    fn a_tab_switch_clears_the_filter_and_the_detail() {
        let mut m = menu();
        m.push_filter('a');
        m.open_detail();
        m.set_tab(Tab::Mcp, Vec::new());
        assert_eq!(m.tab(), Tab::Mcp);
        assert!(m.filter().is_empty());
        assert!(!m.detail_open());
        assert_eq!(m.selected(), 0);
    }

    #[test]
    fn the_detail_shows_the_untruncated_text_the_row_cut_off() {
        let long = "word ".repeat(60);
        let mut m = AssetMenu::new(
            Tab::Agents,
            vec![MenuRow::new(
                "alpha",
                vec!["s".into(), "short".into()],
                long.clone(),
            )],
        );
        m.open_detail();
        // The detail is width-fitted, so it is given a pane wide enough to hold the whole 300-cell
        // text: the point of the case is that the DETAIL does not cut what the ROW's column did.
        let lines = m.detail_lines(400, 0);
        assert!(lines.iter().any(|l| l.text.contains("short")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.text.contains(long.trim_end())),
            "the detail carries the row's full text: {lines:?}"
        );
        assert!(
            !lines.iter().any(|l| l.text.contains('\u{2026}')),
            "no ellipsis in detail"
        );
        assert!(
            lines.iter().any(|l| l.text.contains("Esc back")),
            "{lines:?}"
        );
    }

    #[test]
    fn only_the_mcp_tab_acts_and_its_hints_name_those_keys() {
        assert!(Tab::Mcp.acts());
        assert!(!Tab::Agents.acts());
        let hints = Tab::Mcp.hints();
        for key in ["r reconnect", "x disable", "l log"] {
            assert!(hints.contains(key), "the MCP hints carry {key}: {hints}");
        }
        assert!(!Tab::Agents.hints().contains("reconnect"), "and only there");
    }

    #[test]
    fn the_tabs_cycle_both_ways_and_wrap() {
        assert_eq!(Tab::Agents.next(), Tab::Skills);
        assert_eq!(Tab::Plugins.next(), Tab::Agents);
        assert_eq!(Tab::Agents.prev(), Tab::Plugins);
    }

    #[test]
    fn a_slash_command_names_its_tab() {
        for tab in Tab::ALL {
            assert_eq!(Tab::from_command(tab.title()), Some(tab));
        }
        assert_eq!(Tab::from_command("hooks"), None);
    }

    #[test]
    fn the_frame_ends_with_the_status_line_and_fits_the_width() {
        let m = menu();
        let lines = m.lines(80, &[(Tab::Agents, 2)]);
        let last = &lines.last().unwrap().text;
        assert!(last.contains("Esc close"), "the hints stay: {last}");
        for line in &lines {
            assert!(
                line.text.chars().count() <= 80,
                "{} is {} cells",
                line.text,
                line.text.chars().count()
            );
        }
    }

    #[test]
    fn a_summary_renders_every_tab_it_is_given() {
        let s = AssetMenu::summary(&[(Tab::Agents, 6), (Tab::Skills, 5), (Tab::Mcp, 2)]);
        assert_eq!(s, "agents: 6 \u{b7} skills: 5 \u{b7} mcp: 2");
    }
}
