//! The composer's caret model (**T-10**, `crates/jack-tui`). **OPERATOR-SPECIFIED** via
//! `docs/TUI_ARCHITECTURE_SPEC.md` — provenance is `operator-specified`, never `observed`.
//!
//! Before this, the composer was a bare `String` with a column index that only a mouse click ever
//! moved (the T-10 caret defect): Backspace deleted the last char regardless of where the caret was,
//! and there were no forward/word/line motions. This is the real model the keys drive: insert AT
//! the caret, delete back/forward, word and line motions. Pure, so it is unit-tested directly.
//!
//! T-11 (multiline), T-12 (history) and T-16 (double-Esc) all sit on this — do not re-implement a
//! second caret.
//!
//! **#530** adds the one kill operation §3.2 names that was missing:
//! [`Composer::kill_to_line_start`] (`Ctrl-U`). It is a **line** kill — the caret moves to the start
//! of its physical line, never to offset 0 of a multiline buffer — and it is **operator-specified**
//! from §3.2 plus the readline convention the issue cites, not observed from an external CLI.
//!
//! **T-12** adds the bounded input history here: [`Composer::remember`] records a submitted prompt,
//! and [`Composer::history_prev`] / [`Composer::history_next`] walk it. The **empty-composer split**
//! (issue #215) lives in the key reader, not here: the bare arrows SCROLL while the composer is
//! empty (reading) and reach this history only while it is non-empty (editing).

/// How many submitted prompts the history keeps before it drops the oldest (**T-12**).
const HISTORY_MAX: usize = 100;

/// A caret over the composer text. `caret` is a **char** index (0..=len), so multi-byte glyphs move
/// one keystroke at a time and never split a character.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    text: String,
    caret: usize,
    /// Previously submitted prompts, oldest first (**T-12**).
    history: Vec<String>,
    /// `Some(i)` while the composer shows `history[i]`; `None` on the fresh line. This is the
    /// "browsing vs editing" state that lets a recalled entry be told from the user's own draft.
    nav: Option<usize>,
    /// The line the user was editing when history navigation began, restored when forwarding past
    /// the newest entry — readline's behaviour, so a recall is not a one-way edit loss.
    draft: String,
}

impl Composer {
    /// A fresh, empty composer with the caret at 0.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The composer's text.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The caret's position as a char index.
    #[must_use]
    pub fn caret(&self) -> usize {
        self.caret
    }

    /// Whether the composer is empty — the **reading-vs-editing** condition (T-12, #215): the bare
    /// Up/Down arrows scroll the transcript while this is true and walk the input history when false.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replace the text wholesale and park the caret at its end (typing, a click, an accept). A
    /// replacement is a *fresh edit*, not a history recall, so it leaves history navigation.
    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.caret = self.len();
        self.nav = None;
    }

    /// Clear the composer and return what was cleared — for T-16 to push onto history.
    pub fn clear(&mut self) -> String {
        self.caret = 0;
        self.nav = None;
        self.draft.clear();
        std::mem::take(&mut self.text)
    }

    /// Record a submitted prompt in the input history (**T-12**): blank prompts are ignored and an
    /// immediate repeat of the newest entry is collapsed; the history is bounded to [`HISTORY_MAX`]
    /// by dropping the oldest. Recording also returns navigation to the fresh line.
    pub fn remember(&mut self, prompt: &str) {
        if !prompt.trim().is_empty() && self.history.last().map(String::as_str) != Some(prompt) {
            if self.history.len() == HISTORY_MAX {
                self.history.remove(0);
            }
            self.history.push(prompt.to_string());
        }
        self.nav = None;
        self.draft.clear();
    }

    /// Recall the previous (older) submitted prompt — `Up` (**T-12**). Returns whether the composer
    /// changed; `false` lets the caller fall back to its normal job (scrolling).
    ///
    /// A **draft** is left only when its caret sits on the **first** line: on a multiline draft `Up`
    /// would otherwise mean a line motion, which this minimal version does not implement, so it is a
    /// deliberate no-op rather than a surprise recall. While already browsing, the gate is dropped —
    /// a recalled entry is one unit, so its internal lines do not block `Up`.
    pub fn history_prev(&mut self) -> bool {
        if self.nav.is_none() && self.line_col().0 != 0 {
            return false;
        }
        let prev = match self.nav {
            None => {
                if self.history.is_empty() {
                    return false;
                }
                self.draft = std::mem::take(&mut self.text);
                self.history.len() - 1
            }
            Some(0) => return false, // already at the oldest entry
            Some(i) => i - 1,
        };
        self.show(self.history[prev].clone(), Some(prev));
        true
    }

    /// Move forward (newer) through the history — `Down` (**T-12**). Returns whether the composer
    /// changed. Stepping past the newest entry restores the saved draft and leaves history mode.
    /// Symmetric line gate: only a caret on the **last** line may leave a multiline entry.
    pub fn history_next(&mut self) -> bool {
        let i = match self.nav {
            None => return false,
            Some(i) => i,
        };
        if self.line_col().0 + 1 != self.line_count() {
            return false;
        }
        if i + 1 < self.history.len() {
            self.show(self.history[i + 1].clone(), Some(i + 1));
        } else {
            let draft = std::mem::take(&mut self.draft);
            self.show(draft, None);
        }
        true
    }

    /// Place `text` under history index `nav`, caret at its end — the one place a recall writes the
    /// buffer, kept off [`Composer::set`] so that `set` (a normal edit) can reset navigation without
    /// discarding a recall.
    fn show(&mut self, text: String, nav: Option<usize>) {
        self.text = text;
        self.caret = self.len();
        self.nav = nav;
    }

    /// Insert a newline at the caret (**T-11**). The explicit-modifier (`shift+Enter`) and the
    /// trailing-backslash paths both funnel here, so a trailing `\` is deleted first by the caller
    /// and this is the single place a `\n` enters the buffer.
    pub fn insert_newline(&mut self) {
        self.insert('\n');
    }

    /// Insert `s` at the caret as **one** edit (bracketed paste, **T-14**): the whole string in a
    /// single buffer mutation, with the caret landing after it. The caller distinguishes a paste
    /// from typing by the event kind, not here.
    pub fn insert_str(&mut self, s: &str) {
        let at = self.byte_at(self.caret);
        self.text.insert_str(at, s);
        self.caret += s.chars().count();
    }

    /// The composer's text split into physical lines (`\n`-separated); always at least one, so a
    /// multiline composer (T-11) can be drawn without a special empty case.
    pub fn lines(&self) -> std::str::Split<'_, char> {
        self.text.split('\n')
    }

    /// The number of physical lines (T-11) — the composer's rendered height. Always ≥ 1.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.text.split('\n').count()
    }

    /// The caret's `(line, column)` as char indices (**T-11**) — where the terminal cursor is
    /// parked. `column` is a char count within its line (not a byte offset), matching the renderer.
    #[must_use]
    pub fn line_col(&self) -> (usize, usize) {
        let mut line = 0usize;
        let mut col = 0usize;
        for c in self.text.chars().take(self.caret) {
            if c == '\n' {
                line += 1;
                col = 0;
            } else {
                col += 1;
            }
        }
        (line, col)
    }

    /// Insert `c` at the caret and step the caret past it.
    pub fn insert(&mut self, c: char) {
        let at = self.byte_at(self.caret);
        self.text.insert(at, c);
        self.caret += 1;
    }

    /// Delete the char BEFORE the caret (Backspace).
    pub fn delete_back(&mut self) {
        if self.caret == 0 {
            return;
        }
        let lo = self.byte_at(self.caret - 1);
        let hi = self.byte_at(self.caret);
        self.text.replace_range(lo..hi, "");
        self.caret -= 1;
    }

    /// Delete the char AT the caret (Delete / forward-delete).
    pub fn delete_forward(&mut self) {
        if self.caret >= self.len() {
            return;
        }
        let lo = self.byte_at(self.caret);
        let hi = self.byte_at(self.caret + 1);
        self.text.replace_range(lo..hi, "");
    }

    /// Move the caret one char left (no-op at 0).
    pub fn move_left(&mut self) {
        self.caret = self.caret.saturating_sub(1);
    }

    /// Move the caret one char right (no-op at the end).
    pub fn move_right(&mut self) {
        if self.caret < self.len() {
            self.caret += 1;
        }
    }

    /// Delete from the caret back to the **start of the current physical line** (`Ctrl-U`,
    /// readline's `unix-line-discard`, #530). The caret lands on the line start; nothing before the
    /// preceding `\n` is touched, so a multiline buffer keeps its earlier lines.
    ///
    /// **OPERATOR-SPECIFIED, not observed:** `docs/TUI_ARCHITECTURE_SPEC.md` §3.2 lists
    /// `cursor.deleteToLineStart()` among the editor's "emacs-style kill operations", and the issue
    /// cites the convention every readline shell follows. Note this is **not** [`Composer::home`]:
    /// `home` moves to offset 0 of the WHOLE buffer, which on a multiline draft would eat the lines
    /// above. The kill therefore computes the line start here (the same walk as
    /// [`Composer::line_col`], whose column IS the distance back to the line start).
    pub fn kill_to_line_start(&mut self) {
        let (_, col) = self.line_col();
        if col == 0 {
            return;
        }
        let lo = self.byte_at(self.caret - col);
        let hi = self.byte_at(self.caret);
        self.text.replace_range(lo..hi, "");
        self.caret -= col;
    }

    /// Delete from the caret back to the start of the previous **word** (`Ctrl-W`, readline's
    /// `unix-word-rubout`, #771). Whitespace before the caret goes first, then the run of
    /// non-whitespace — so `^W` on `"foo bar  |"` leaves `"foo "`, exactly as bash does.
    ///
    /// Like [`Composer::kill_to_line_start`] the kill is **line-confined**: the backward walk stops
    /// at the caret's own line start instead of crossing a `\n` and joining lines. That is the
    /// option the issue allows, and it matches what `ctrl+u` already does, so the two kills agree
    /// about where a line ends. At column 0 it is a no-op.
    pub fn kill_word_back(&mut self) {
        let (_, col) = self.line_col();
        if col == 0 {
            return;
        }
        // Both walks stop at the line start, which is `col` chars back of the caret.
        let line_start = self.caret - col;
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.caret;
        while i > line_start && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > line_start && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        if i == self.caret {
            return;
        }
        let lo = self.byte_at(i);
        let hi = self.byte_at(self.caret);
        self.text.replace_range(lo..hi, "");
        self.caret = i;
    }

    /// Move the caret to the start of the line.
    pub fn home(&mut self) {
        self.caret = 0;
    }

    /// Move the caret to the start of its physical LINE (`Ctrl-A`, readline's `beginning-of-line`).
    ///
    /// Distinct from [`Composer::home`], which is offset 0 of the WHOLE buffer: on a multiline
    /// draft `home` jumps above the caret's own line. Same walk as
    /// [`Composer::kill_to_line_start`] — `line_col`'s column IS the distance back to the line
    /// start — so the two chords agree about where the line begins, and `ctrl+u` at column 0
    /// matches `ctrl+a` being a no-op there.
    pub fn line_start(&mut self) {
        let (_, col) = self.line_col();
        self.caret -= col;
    }

    /// Move the caret to the end of the line.
    pub fn end(&mut self) {
        self.caret = self.len();
    }

    /// Move the caret one WORD left: skip spaces, then the run of non-spaces.
    pub fn word_left(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.caret;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        self.caret = i;
    }

    /// Move the caret one WORD right: skip spaces, then the run of non-spaces.
    pub fn word_right(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let n = chars.len();
        let mut i = self.caret;
        while i < n && chars[i].is_whitespace() {
            i += 1;
        }
        while i < n && !chars[i].is_whitespace() {
            i += 1;
        }
        self.caret = i;
    }

    fn len(&self) -> usize {
        self.text.chars().count()
    }

    /// Byte offset of char index `char_idx`, or the text length when at/after the end.
    fn byte_at(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(b, _)| b)
            .unwrap_or(self.text.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn insert_lands_at_the_caret_not_the_end() {
        let mut c = Composer::new();
        c.set("ac");
        c.home();
        c.insert('b'); // caret 0 → "bac"? no: home = 0, insert b before 'a'
        assert_eq!(c.text(), "bac");
        assert_eq!(c.caret(), 1);
    }

    #[test]
    fn backspace_deletes_before_the_caret_anywhere() {
        let mut c = Composer::new();
        c.set("abc");
        c.home();
        c.move_right(); // caret between a and b
        c.delete_back(); // removes 'a'
        assert_eq!(c.text(), "bc");
        assert_eq!(c.caret(), 0);
    }

    #[test]
    fn delete_forward_removes_at_the_caret() {
        let mut c = Composer::new();
        c.set("abc");
        c.home();
        c.delete_forward(); // removes 'a'
        assert_eq!(c.text(), "bc");
    }

    #[test]
    fn insert_str_lands_at_the_caret_as_one_edit() {
        // T-14: a paste is inserted whole, at the caret, with the caret landing after it.
        let mut c = Composer::new();
        c.set("ab");
        c.home();
        c.move_right(); // caret between a and b
        c.insert_str("XY");
        assert_eq!(c.text(), "aXYb");
        assert_eq!(c.caret(), 3);
    }

    #[test]
    fn word_motions_skip_spaces() {
        let mut c = Composer::new();
        c.set("foo bar baz");
        c.word_left();
        assert_eq!(c.caret(), 8); // start of "baz"
        c.word_left();
        assert_eq!(c.caret(), 4); // start of "bar"
        c.word_right();
        assert_eq!(c.caret(), 7); // end of "bar"
    }

    #[test]
    fn kill_to_line_start_removes_only_the_current_lines_prefix() {
        // #530 (spec §3.2 `deleteToLineStart`): readline's Ctrl-U — from the caret back to the
        // start of THIS physical line, and no further.
        let mut c = Composer::new();
        c.set("hello world");
        c.home();
        for _ in 0..5 {
            c.move_right(); // caret after "hello"
        }
        c.kill_to_line_start();
        assert_eq!(c.text(), " world", "only the prefix up to the caret goes");
        assert_eq!(c.caret(), 0, "the caret lands on the line start");

        // Column 0 is a no-op: there is nothing to the line's start to kill.
        c.kill_to_line_start();
        assert_eq!(c.text(), " world");
        assert_eq!(c.caret(), 0);

        // The trap: `home()` is offset 0 of the WHOLE buffer, so a multiline buffer must keep the
        // lines before the caret's line. Caret inside "two" → line 1, column 0 after the kill.
        let mut m = Composer::new();
        m.set("one\ntwo\nthree");
        m.home();
        for _ in 0..6 {
            m.move_right(); // past "one\n" (4) and into "two" (col 2)
        }
        assert_eq!(m.line_col(), (1, 2));
        m.kill_to_line_start();
        assert_eq!(
            m.text(),
            "one\no\nthree",
            "the first line survives the kill"
        );
        assert_eq!(m.line_col(), (1, 0), "the caret is at the start of line 1");
        assert_eq!(m.caret(), 4, "line 1 start is offset 4, NOT offset 0");
    }

    /// #771: `ctrl+w` is readline's `unix-word-rubout` — whitespace first, then the word.
    #[test]
    fn kill_word_back_removes_the_word_and_the_space_before_it() {
        let mut c = Composer::new();
        c.set("foo bar  ");
        c.end();
        c.kill_word_back();
        assert_eq!(c.text(), "foo ", "the trailing spaces and `bar` both go");
        assert_eq!(c.caret(), 4, "the caret lands where the word began");

        c.kill_word_back();
        assert_eq!(c.text(), "", "the next press takes `foo` and its space");

        // At the buffer start there is nothing left: a no-op, never an underflow.
        c.kill_word_back();
        assert_eq!(c.text(), "");
        assert_eq!(c.caret(), 0);
    }

    /// The trap the issue names: the kill must stop at the caret's own line start, not join lines.
    #[test]
    fn kill_word_back_stops_at_the_line_start() {
        let mut m = Composer::new();
        m.set("one\ntwo");
        m.end();
        assert_eq!(m.line_col(), (1, 3));
        m.kill_word_back();
        assert_eq!(m.text(), "one\n", "`two` goes, the `\\n` stays");
        assert_eq!(
            m.line_col(),
            (1, 0),
            "and the caret sits at that line start"
        );

        // Column 0 is a no-op: the previous line is not eaten.
        m.kill_word_back();
        assert_eq!(m.text(), "one\n", "line 0 survives");
    }

    /// A caret mid-line kills back to the word boundary on ITS line, never past it.
    #[test]
    fn kill_word_back_from_a_caret_inside_a_line_is_confined_to_the_line() {
        let mut m = Composer::new();
        m.set("alpha beta\ngamma delta");
        m.home();
        for _ in 0..13 {
            m.move_right(); // line 1 starts at offset 11, so 13 is column 2 — inside "gamma"
        }
        assert_eq!(m.line_col(), (1, 2));
        m.kill_word_back();
        // "ga" goes: the kill is confined to line 1 and never crosses the `\n` into "beta".
        assert_eq!(m.text(), "alpha beta\nmma delta", "line 0 untouched");
        assert_eq!(m.line_col(), (1, 0));
    }

    #[test]
    fn home_and_end_span_the_line() {
        let mut c = Composer::new();
        c.set("hello");
        c.home();
        assert_eq!(c.caret(), 0);
        c.end();
        assert_eq!(c.caret(), 5);
    }

    /// #178 site 2: `ctrl+a` is readline's `beginning-of-line`. Same trap as the `ctrl+u` kill test
    /// above — [`Composer::home`] is offset 0 of the WHOLE buffer, so on a multiline draft the
    /// movement must stop at the caret's own line start, not jump above it.
    #[test]
    fn line_start_stops_at_the_current_line_not_the_buffer() {
        let mut c = Composer::new();
        c.set("one\ntwo\nthree");
        c.home();
        for _ in 0..6 {
            c.move_right(); // past "one\n" (4) and into "two" (col 2)
        }
        assert_eq!(c.line_col(), (1, 2));
        c.line_start();
        assert_eq!(c.line_col(), (1, 0), "the caret is at the start of line 1");
        assert_eq!(c.caret(), 4, "line 1 start is offset 4, NOT offset 0");
        assert_eq!(c.text(), "one\ntwo\nthree", "a move changes no text");

        // At column 0 it is a no-op, matching `ctrl+u` having nothing to kill there.
        c.line_start();
        assert_eq!(c.caret(), 4);

        // It also agrees with the kill: whatever `line_start` reaches, `kill_to_line_start`
        // empties. One walk, so the two chords cannot drift apart.
        c.move_right();
        c.move_right();
        c.line_start();
        assert_eq!(c.caret(), 4);
    }

    #[test]
    fn a_newline_makes_a_second_line_at_the_caret() {
        let mut c = Composer::new();
        c.set("ab");
        c.end();
        c.insert_newline();
        c.insert('c');
        assert_eq!(c.text(), "ab\nc");
        assert_eq!(c.line_count(), 2);
        assert_eq!(c.line_col(), (1, 1));
    }

    #[test]
    fn line_col_tracks_the_caret_across_lines() {
        let mut c = Composer::new();
        c.set("one\ntwo\nthree");
        assert_eq!(c.line_count(), 3);
        c.home();
        assert_eq!(c.line_col(), (0, 0));
        c.move_right();
        c.move_right();
        c.move_right(); // caret just past "one" == (0,3)
        assert_eq!(c.line_col(), (0, 3));
        c.move_right(); // onto the '\n' == start of line 1
        assert_eq!(c.line_col(), (1, 0));
        c.end();
        assert_eq!(c.line_col(), (2, 5));
    }

    #[test]
    fn history_recalls_oldest_first_and_returns_to_the_draft() {
        // T-12: submit two prompts, recall newest then older, and step forward past the newest to
        // the draft that was being edited.
        let mut c = Composer::new();
        c.remember("first");
        c.remember("second");
        c.set("draft"); // the user is now editing a fresh line
        assert!(c.history_prev());
        assert_eq!(c.text(), "second");
        assert!(c.history_prev());
        assert_eq!(c.text(), "first");
        assert!(!c.history_prev(), "the oldest entry is a floor");
        assert_eq!(c.text(), "first");
        assert!(c.history_next());
        assert_eq!(c.text(), "second");
        assert!(c.history_next());
        assert_eq!(c.text(), "draft", "past the newest entry the draft returns");
    }

    #[test]
    fn history_ignores_blank_and_immediate_repeat() {
        let mut c = Composer::new();
        c.remember("   ");
        c.remember("only");
        c.remember("only");
        c.set("x");
        assert!(c.history_prev());
        assert_eq!(c.text(), "only");
        assert!(
            !c.history_prev(),
            "no duplicate and no blank entry was kept"
        );
    }

    #[test]
    fn history_is_bounded_to_the_max() {
        let mut c = Composer::new();
        for n in 0..(HISTORY_MAX + 5) {
            c.remember(&format!("p{n}"));
        }
        c.set("x");
        for _ in 0..HISTORY_MAX {
            assert!(c.history_prev());
        }
        assert_eq!(c.text(), "p5", "the oldest five were dropped");
    }

    #[test]
    fn recall_from_a_multiline_draft_needs_the_first_line() {
        // T-12: a caret below the first line of a multiline draft must NOT be hijacked into a recall.
        let mut c = Composer::new();
        c.remember("kept");
        c.set("a\nb");
        c.end(); // caret on line 1
        assert_eq!(c.line_col().0, 1);
        assert!(!c.history_prev());
        assert_eq!(c.text(), "a\nb");
    }
}
