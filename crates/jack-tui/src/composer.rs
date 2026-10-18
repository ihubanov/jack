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

/// A caret over the composer text. `caret` is a **char** index (0..=len), so multi-byte glyphs move
/// one keystroke at a time and never split a character.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    text: String,
    caret: usize,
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

    /// Whether the composer is empty (the Up/Down-scroll condition, T-12).
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Replace the text wholesale and park the caret at its end (typing, a click, an accept).
    pub fn set(&mut self, text: impl Into<String>) {
        self.text = text.into();
        self.caret = self.len();
    }

    /// Clear the composer and return what was cleared — for T-16 to push onto history.
    pub fn clear(&mut self) -> String {
        self.caret = 0;
        std::mem::take(&mut self.text)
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

    /// Move the caret to the start of the line.
    pub fn home(&mut self) {
        self.caret = 0;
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
    fn home_and_end_span_the_line() {
        let mut c = Composer::new();
        c.set("hello");
        c.home();
        assert_eq!(c.caret(), 0);
        c.end();
        assert_eq!(c.caret(), 5);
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
}
