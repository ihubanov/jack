//! The `AskUserQuestion` dialog (#431) — the `Ui::request_question` presentation.
//!
//! ## What is pinned, and what is not
//!
//! Jack draws this layout cell-exact at 120×40 under a real pty. The pinned shapes:
//!
//! ```text
//!  ☐ Colour
//! Which colour should the banner be?
//! ❯ 1. Red
//!      A warm accent
//!   2. Blue
//!      A cool accent
//!   3. Type something.
//! ────────────────────────────────────────────────────────────
//!   4. Chat about this
//! Enter to select · ↑/↓ to navigate · Esc to cancel
//! ```
//!
//! — the `☐ <header>` chip row, the question, `1.`-numbered options each with its `❯` cursor and
//! its description indented on the next line, the injected `Type something.` / `Chat about this`
//! rows, and the footer. With two or more questions the chip row grows a
//! `← ☐ <h1> ☐ <h2> ✔ Submit →` strip and the footer reads
//! `Enter to select · Tab/Arrow keys to navigate · Esc to cancel`. A `multiSelect` question draws
//! `[ ]`/`[✔]` checkboxes on each option.
//!
//! The **injected rows and the retry text are part of Jack's fixed idiom**; `Chat about this` is
//! drawn, and it has **no binding here** — Jack has no behaviour behind it, so pressing it is not
//! offered rather than invented. `ctrl+g to edit in VS Code` is likewise **held, not drawn**.
//!
//! ## What this type owns
//!
//! The presentation and the cursor/toggle state machine — [`QuestionDialog::apply`] maps one key to
//! a [`QuestionOutcome`]. It never draws to a terminal and never knows about jack-tools; the caller
//! converts the outcome into whichever answer type its seam carries. Same split as
//! [`crate::RewindDialog`].

use serde::{Deserialize, Serialize};

/// One option of a [`DialogQuestion`], as the model declared it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogChoice {
    /// The display text (`label`).
    pub label: String,
    /// The trade-off explanation drawn under the label (`description`).
    pub description: String,
    /// Optional preview body (`preview`). Carried but not drawn: the side-by-side preview layout
    /// was never captured, so it is **held, not invented**.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// One question the dialog asks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DialogQuestion {
    /// The complete question text.
    pub question: String,
    /// The short chip label.
    pub header: String,
    /// The choices, 2–4 of them.
    pub options: Vec<DialogChoice>,
    /// Whether more than one choice may be selected.
    #[serde(default)]
    pub multi_select: bool,
}

/// The extra rows every observed dialog carried, after the model's own options.
///
/// They are **not** model options and are never reported as an answer as themselves:
/// `Type something.` opens the inline field ([`QuestionDialog::typing`]) whose text becomes the
/// answer, and `Chat about this` reports [`QuestionOutcome::Discuss`]. Drawn because the observation
/// showed them.
const TYPE_SOMETHING: &str = "Type something.";
const CHAT_ABOUT_THIS: &str = "Chat about this";

/// The caret drawn at the end of the inline free-text field, so the open field reads as a field
/// rather than as a row that happens to have a space in it.
const FIELD_CARET: char = '\u{258f}';

/// How one key changed the dialog, or what the human decided.
///
/// `Serialize`/`Deserialize` because it rides [`crate::InputEvent::QuestionResolved`], and that
/// enum is serialised with the rest of the input events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QuestionOutcome {
    /// The cursor, a checkbox, or a question changed — keep the dialog open and redraw.
    Continue,
    /// The human answered everything: one `(question, chosen labels)` pair per question, in order.
    Answered {
        /// One `(question, chosen labels)` entry per question, in the order asked.
        selections: Vec<(String, Vec<String>)>,
    },
    /// The human declined (`Esc`) — the observed `User declined to answer questions` path.
    Declined,
    /// The human picked `Type something.` and `Enter` submitted `text` for question `index`
    /// (0-based). Only a non-empty field submits — an empty `Enter` leaves the dialog open.
    ///
    /// A free-text answer travels as an ordinary answer value (`"Which colour…"="Mauve"`), so the
    /// caller can treat `text` as a label and stay inside the answer contract Jack already emits.
    FreeText {
        /// Which question (0-based) the text is an answer to.
        index: usize,
        /// Exactly what the human typed, unparsed.
        text: String,
    },
    /// The human picked `Chat about this`: they want to discuss the question rather than choose.
    /// The caller closes the dialog, tells the model so, and ends the turn.
    Discuss,
}

/// Whether a key means "up", "down", "left", "right", "select", "back" or "submit" to the dialog.
///
/// The composer's keymap is the human's; these are the dialog's own verbs and mirror
/// [`crate::DialogKey`] plus the arrows the observation used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionKey {
    /// `↑`.
    Up,
    /// `↓`.
    Down,
    /// `Tab` / `→` — leave the option list for the submit strip.
    Next,
    /// `shift+Tab` / `←` — back to the previous question.
    Back,
    /// `Enter` — select / toggle / submit.
    Select,
    /// `Esc` — decline.
    Cancel,
}

/// The `AskUserQuestion` dialog: the questions plus the cursor, checkbox and step state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionDialog {
    questions: Vec<DialogQuestion>,
    /// Where the cursor is: `(question index, row index)`. A row index past the model's options is
    /// one of the injected rows, which have no answer of their own.
    cursor: (usize, usize),
    /// The labels selected so far, per question. A single-select question holds at most one.
    selected: Vec<Vec<String>>,
    /// `true` once the dialog has moved to the final submit step.
    at_submit: bool,
    /// The open inline free-text field, when `Type something.` was picked: the question it answers
    /// and the text typed so far. `None` while the list has the keyboard — the field is a MODE of
    /// this dialog, so Esc leaves it and returns to the list rather than declining.
    field: Option<(usize, String)>,
}

impl QuestionDialog {
    /// Build the dialog for `questions`.
    ///
    /// An empty list is a programming error at the seam (the tool validates 1–4 before asking), so
    /// it yields a dialog with no questions whose every key is [`QuestionOutcome::Declined`] —
    /// fail closed rather than ask nothing forever.
    #[must_use]
    pub fn from_questions(questions: Vec<DialogQuestion>) -> Self {
        let selected = vec![Vec::new(); questions.len()];
        Self {
            questions,
            cursor: (0, 0),
            selected,
            at_submit: false,
            field: None,
        }
    }

    /// The questions being asked.
    #[must_use]
    pub fn questions(&self) -> &[DialogQuestion] {
        &self.questions
    }

    /// The row count of question `index`'s option list, including the injected rows.
    fn rows(&self, index: usize) -> usize {
        self.questions
            .get(index)
            .map(|q| q.options.len() + 2) // + Type something. + Chat about this
            .unwrap_or(0)
    }

    /// Whether question `index` currently holds any selection (drives the `☐`/`☒` chip).
    #[must_use]
    pub fn is_answered(&self, index: usize) -> bool {
        self.selected.get(index).is_some_and(|s| !s.is_empty())
    }

    /// The chip row: `☐ <header>` per question in the observed single-question form, and the
    /// `← … ✔ Submit →` strip once a second question exists.
    #[must_use]
    pub fn header_row(&self) -> String {
        let chips = self
            .questions
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let glyph = if self.is_answered(i) {
                    '\u{2612}'
                } else {
                    '\u{2610}'
                };
                format!("{glyph} {}", q.header)
            })
            .collect::<Vec<_>>()
            .join("  ");
        if self.questions.len() > 1 {
            format!("\u{2190}  {chips}  \u{2714} Submit  \u{2192}")
        } else {
            format!(" {chips}")
        }
    }

    /// The footer hint for this dialog's shape.
    #[must_use]
    pub fn footer(&self) -> String {
        if self.typing() {
            // The field is open: the verbs in the footer are the field's, not the list's.
            "Enter to answer \u{b7} Esc to go back".to_string()
        } else if self.at_submit {
            "Enter to submit \u{b7} Esc to cancel".to_string()
        } else if self.questions.len() > 1 {
            "Enter to select \u{b7} Tab/Arrow keys to navigate \u{b7} Esc to cancel".to_string()
        } else {
            "Enter to select \u{b7} \u{2191}/\u{2193} to navigate \u{b7} Esc to cancel".to_string()
        }
    }

    /// The option rows for question `index`, with the `[ ]`/`[✔]` checkbox (multiSelect only) and
    /// the `❯` cursor on the current row.
    #[must_use]
    pub fn option_rows(&self, index: usize) -> Vec<String> {
        let Some(question) = self.questions.get(index) else {
            return Vec::new();
        };
        let chosen = self.selected.get(index).cloned().unwrap_or_default();
        let cursor = self.cursor.1;
        let mut out = Vec::new();
        for (i, option) in question.options.iter().enumerate() {
            let marker = if question.multi_select {
                let tick = if chosen.contains(&option.label) {
                    '\u{2714}'
                } else {
                    ' '
                };
                format!("[{tick}] ")
            } else {
                String::new()
            };
            let line = format!("{}. {marker}{}", i + 1, option.label);
            out.push(if i == cursor {
                format!("\u{276f} {line}")
            } else {
                format!("  {line}")
            });
            // The description hangs indented under its label, as observed — the same indent
            // whether or not the row carries the cursor.
            out.push(format!("     {}", option.description));
        }
        // The injected rows, numbered on from the model's own options.
        let base = question.options.len();
        for (offset, label) in [TYPE_SOMETHING, CHAT_ABOUT_THIS].iter().enumerate() {
            let row = base + offset;
            // The open field replaces `Type something.` on its own row, so the text is visibly an
            // edit of that row and not a second thing beside it.
            let line = match &self.field {
                Some((field_index, text)) if *field_index == index && offset == 0 => {
                    format!("{}. {text}{FIELD_CARET}", row + 1)
                }
                _ => format!("{}. {label}", row + 1),
            };
            out.push(if row == cursor {
                format!("\u{276f} {line}")
            } else {
                format!("  {line}")
            });
            if !question.multi_select {
                out.push(String::new());
            }
        }
        out
    }

    /// The submit step's body: `Review your answers`, one `● <question>` + `  → <answer>` per
    /// answered question, then the prompt and its two options.
    #[must_use]
    pub fn submit_rows(&self) -> Vec<String> {
        let mut out = vec!["Review your answers".to_string()];
        for (i, question) in self.questions.iter().enumerate() {
            out.push(format!(" \u{25cf} {}", question.question));
            let chosen = self.selected.get(i).cloned().unwrap_or_default();
            let answer = if chosen.is_empty() {
                "(not answered)".to_string()
            } else {
                chosen.join(", ")
            };
            out.push(format!("   \u{2192} {answer}"));
        }
        out.push(String::new());
        out.push("Ready to submit your answers?".to_string());
        out.push("\u{276f} 1. Submit answers".to_string());
        out.push("  2. Cancel".to_string());
        out
    }

    /// Every row of the frame, for drawing and for the byte-shaped assertions.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![self.header_row()];
        if self.at_submit {
            out.extend(self.submit_rows());
        } else {
            let (index, _) = self.cursor;
            if let Some(question) = self.questions.get(index) {
                out.push(question.question.clone());
            }
            out.extend(self.option_rows(index));
        }
        out.push(String::new());
        out.push(self.footer());
        out
    }

    /// Apply one key, advancing the state machine.
    ///
    /// The observed semantics (driven one key at a time against the drawn frame):
    /// `↑`/`↓` move the cursor; `Enter` on an option **toggles** it in a multiSelect question and
    /// **chooses** it in a single-select one; a completed question advances to the next, or — on
    /// the last — to the submit step; a second `Enter` on `Submit answers` reports the answers.
    /// `Esc` declines at any point. `Type something.` reports [`QuestionOutcome::FreeText`].
    pub fn apply(&mut self, key: QuestionKey) -> QuestionOutcome {
        if self.questions.is_empty() {
            return QuestionOutcome::Declined;
        }
        // The inline field owns the keys while it is open, so Esc goes back to the list instead of
        // declining and nothing below can move the cursor out from under it.
        if let Some((index, text)) = self.field.clone() {
            return match key {
                // An empty field is not an answer: Enter on it leaves the dialog where it is.
                QuestionKey::Select => {
                    if text.trim().is_empty() {
                        return QuestionOutcome::Continue;
                    }
                    // The typed text IS this question's answer, recorded exactly as a chosen label
                    // would be, so the caller never receives the text by a second route.
                    self.field = None;
                    self.selected[index] = vec![text.clone()];
                    // More questions behind this one: settle it and move on, like a choice does.
                    if index + 1 < self.questions.len() {
                        self.cursor = (index + 1, 0);
                        return QuestionOutcome::Continue;
                    }
                    // On the last question of a lone question, typing IS the answer.
                    if self.questions.len() == 1 {
                        return QuestionOutcome::FreeText { index, text };
                    }
                    // …on the last of several, everything is settled at once.
                    return QuestionOutcome::Answered {
                        selections: self.answers(),
                    };
                }
                QuestionKey::Cancel => {
                    self.field = None;
                    QuestionOutcome::Continue
                }
                // The arrows keep their text; they are the dialog's verbs, not the field's.
                QuestionKey::Up | QuestionKey::Down | QuestionKey::Next | QuestionKey::Back => {
                    QuestionOutcome::Continue
                }
            };
        }
        if key == QuestionKey::Cancel {
            return QuestionOutcome::Declined;
        }
        if self.at_submit {
            return match key {
                // The submit step draws a two-row cursor, but only `Select` was observed acting on
                // it, so the arrows change nothing rather than inventing a selection.
                QuestionKey::Up | QuestionKey::Down | QuestionKey::Next | QuestionKey::Back => {
                    QuestionOutcome::Continue
                }
                QuestionKey::Select => QuestionOutcome::Answered {
                    selections: self.answers(),
                },
                // `Cancel` was handled above; `apply` is the only entry point.
                QuestionKey::Cancel => QuestionOutcome::Declined,
            };
        }
        let (index, row) = self.cursor;
        let question = match self.questions.get(index) {
            Some(q) => q,
            None => return QuestionOutcome::Declined,
        };
        let base = question.options.len();
        match key {
            QuestionKey::Up => {
                self.cursor.1 = if row == 0 { 0 } else { row - 1 };
                QuestionOutcome::Continue
            }
            QuestionKey::Down => {
                self.cursor.1 = (row + 1).min(self.rows(index) - 1);
                QuestionOutcome::Continue
            }
            // Tab/→ past a single-question dialog means submit; with more questions it moves on.
            QuestionKey::Next => {
                if self.questions.len() == 1 && self.is_answered(index) {
                    self.at_submit = true;
                } else {
                    self.advance(index);
                }
                QuestionOutcome::Continue
            }
            QuestionKey::Back => {
                if index > 0 {
                    self.cursor = (index - 1, 0);
                }
                QuestionOutcome::Continue
            }
            QuestionKey::Select => {
                // The injected rows carry no answer of their own.
                if row == base {
                    // `Type something.` OPENS the field; the text arrives by `type_char`/`paste`.
                    self.field = Some((index, String::new()));
                    return QuestionOutcome::Continue;
                }
                if row > base {
                    // `Chat about this`: the human wants to discuss, not choose. The caller closes
                    // the dialog, tells the model, and ends the turn.
                    return QuestionOutcome::Discuss;
                }
                let label = question.options[row].label.clone();
                let slot = &mut self.selected[index];
                if question.multi_select {
                    if let Some(pos) = slot.iter().position(|l| *l == label) {
                        slot.remove(pos);
                    } else {
                        slot.push(label);
                    }
                } else {
                    *slot = vec![label];
                }
                // A single-select choice settles the question immediately, as observed: the next
                // question appears on the same keypress.
                if !question.multi_select {
                    self.advance(index);
                }
                QuestionOutcome::Continue
            }
            QuestionKey::Cancel => unreachable!("handled above"),
        }
    }

    /// Whether the inline free-text field is open — the key reader asks this before treating a
    /// printable character or a paste as text for the field rather than as a dialog verb.
    #[must_use]
    pub fn typing(&self) -> bool {
        self.field.is_some()
    }

    /// Type `c` into the open field. A character arriving with no field open is ignored (the row
    /// for it has not been picked yet).
    pub fn type_char(&mut self, c: char) {
        if let Some((_, text)) = self.field.as_mut() {
            text.push(c);
        }
    }

    /// Paste `text` into the open field as ONE edit. The paste arrives as a single event, so a
    /// block lands in one redraw however many characters it carries.
    pub fn paste(&mut self, text: &str) {
        if let Some((_, field)) = self.field.as_mut() {
            field.push_str(text);
        }
    }

    /// Delete the field's last character. A backspace on an empty field keeps the field open, so
    /// over-deleting never closes it.
    pub fn backspace(&mut self) {
        if let Some((_, text)) = self.field.as_mut() {
            text.pop();
        }
    }

    /// Move to the next question, or to the submit step when this was the last one.
    fn advance(&mut self, index: usize) {
        if index + 1 < self.questions.len() {
            self.cursor = (index + 1, 0);
        } else {
            self.at_submit = true;
        }
    }

    /// The answers collected so far, in question order.
    fn answers(&self) -> Vec<(String, Vec<String>)> {
        self.questions
            .iter()
            .zip(self.selected.iter())
            .map(|(q, labels)| (q.question.clone(), labels.clone()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(label: &str, description: &str) -> DialogChoice {
        DialogChoice {
            label: label.to_string(),
            description: description.to_string(),
            preview: None,
        }
    }

    /// The frame Jack draws for a single-select question (120×40), minus the terminal padding.
    fn single() -> QuestionDialog {
        QuestionDialog::from_questions(vec![DialogQuestion {
            question: "Which colour should the banner be?".into(),
            header: "Colour".into(),
            options: vec![
                choice("Red", "A warm accent"),
                choice("Blue", "A cool accent"),
            ],
            multi_select: false,
        }])
    }

    #[test]
    fn the_single_select_frame_matches_the_observed_layout() {
        let dialog = single();
        let lines = dialog.lines();
        // The chip row, the question, then each option with its description on the next row.
        assert_eq!(lines[0], " \u{2610} Colour");
        assert_eq!(lines[1], "Which colour should the banner be?");
        assert_eq!(lines[2], "\u{276f} 1. Red");
        assert_eq!(lines[3], "     A warm accent");
        assert_eq!(lines[4], "  2. Blue");
        assert_eq!(lines[5], "     A cool accent");
        // The injected rows, numbered on from the model's own options.
        assert_eq!(lines[6], "  3. Type something.");
        assert_eq!(lines[8], "  4. Chat about this");
    }

    #[test]
    fn the_footer_is_the_observed_single_question_hint() {
        assert_eq!(
            single().footer(),
            "Enter to select \u{b7} \u{2191}/\u{2193} to navigate \u{b7} Esc to cancel"
        );
    }

    #[test]
    fn two_questions_draw_the_chip_strip_and_the_tab_footer() {
        let dialog = QuestionDialog::from_questions(vec![
            DialogQuestion {
                question: "Which database?".into(),
                header: "Database".into(),
                options: vec![
                    choice("Postgres", "Relational"),
                    choice("SQLite", "Embedded"),
                ],
                multi_select: false,
            },
            DialogQuestion {
                question: "Which cache?".into(),
                header: "Cache".into(),
                options: vec![choice("Redis", "Networked"), choice("None", "Skip it")],
                multi_select: false,
            },
        ]);
        assert_eq!(
            dialog.header_row(),
            "\u{2190}  \u{2610} Database  \u{2610} Cache  \u{2714} Submit  \u{2192}"
        );
        assert_eq!(
            dialog.footer(),
            "Enter to select \u{b7} Tab/Arrow keys to navigate \u{b7} Esc to cancel"
        );
    }

    #[test]
    fn a_multi_select_question_draws_checkboxes() {
        let dialog = QuestionDialog::from_questions(vec![DialogQuestion {
            question: "Which features do you want to enable?".into(),
            header: "Features".into(),
            options: vec![
                choice("Cache", "Serve repeats from disk"),
                choice("Compress", "Shrink the payload"),
                choice("Metrics", "Emit counters"),
            ],
            multi_select: true,
        }]);
        let lines = dialog.lines();
        assert_eq!(lines[2], "\u{276f} 1. [ ] Cache");
        // The observed multiSelect frame carried no blank line under each description.
        assert_eq!(lines[3], "     Serve repeats from disk");
        assert_eq!(lines[4], "  2. [ ] Compress");
    }

    #[test]
    fn selecting_in_a_single_select_question_advances_to_the_submit_step() {
        let mut dialog = single();
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Continue);
        assert!(dialog.at_submit);
        // The chip is now the answered glyph.
        assert_eq!(dialog.header_row(), " \u{2612} Colour");
        assert_eq!(
            dialog.apply(QuestionKey::Select),
            QuestionOutcome::Answered {
                selections: vec![(
                    "Which colour should the banner be?".to_string(),
                    vec!["Red".to_string()],
                )],
            }
        );
    }

    #[test]
    fn a_multi_select_question_toggles_and_stays_put_until_submitted() {
        let mut dialog = QuestionDialog::from_questions(vec![DialogQuestion {
            question: "Which features do you want to enable?".into(),
            header: "Features".into(),
            options: vec![
                choice("Cache", "Serve repeats from disk"),
                choice("Compress", "Shrink the payload"),
                choice("Metrics", "Emit counters"),
            ],
            multi_select: true,
        }]);
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Continue);
        // Still on question 0 with Cache ticked — a multiSelect Enter toggles, it does not settle.
        assert!(!dialog.at_submit);
        assert_eq!(dialog.option_rows(0)[0], "\u{276f} 1. [\u{2714}] Cache");
        // Down twice puts the cursor on Metrics; select it too.
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Select);
        // Tab reaches the submit strip, and only then does Select report the answer.
        assert_eq!(dialog.apply(QuestionKey::Next), QuestionOutcome::Continue);
        assert!(dialog.at_submit);
        assert_eq!(
            dialog.apply(QuestionKey::Select),
            QuestionOutcome::Answered {
                selections: vec![(
                    "Which features do you want to enable?".to_string(),
                    vec!["Cache".to_string(), "Metrics".to_string()],
                )],
            }
        );
    }

    #[test]
    fn two_questions_answer_in_order() {
        let mut dialog = QuestionDialog::from_questions(vec![
            DialogQuestion {
                question: "Which database?".into(),
                header: "Database".into(),
                options: vec![
                    choice("Postgres", "Relational"),
                    choice("SQLite", "Embedded"),
                ],
                multi_select: false,
            },
            DialogQuestion {
                question: "Which cache?".into(),
                header: "Cache".into(),
                options: vec![choice("Redis", "Networked"), choice("None", "Skip it")],
                multi_select: false,
            },
        ]);
        // Answering the first moves straight to the second, as observed.
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Continue);
        assert_eq!(dialog.option_rows(1)[0], "\u{276f} 1. Redis");
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Continue);
        assert!(dialog.at_submit);
        assert_eq!(
            dialog.apply(QuestionKey::Select),
            QuestionOutcome::Answered {
                selections: vec![
                    ("Which database?".to_string(), vec!["Postgres".to_string()]),
                    ("Which cache?".to_string(), vec!["Redis".to_string()]),
                ],
            }
        );
    }

    #[test]
    fn esc_declines_from_the_option_list_and_from_the_submit_step() {
        let mut dialog = single();
        assert_eq!(dialog.apply(QuestionKey::Cancel), QuestionOutcome::Declined);

        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Select);
        assert!(dialog.at_submit);
        assert_eq!(dialog.apply(QuestionKey::Cancel), QuestionOutcome::Declined);
    }

    #[test]
    fn the_special_row_opens_the_inline_field_rather_than_choosing() {
        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down); // onto "3. Type something."
                                                 // #899: the row OPENS a field; it does not report an empty free-text answer.
        assert_eq!(
            dialog.apply(QuestionKey::Select),
            QuestionOutcome::Continue,
            "picking the row must keep the dialog open"
        );
        assert!(dialog.typing());
    }

    #[test]
    fn the_open_field_draws_the_typed_text_on_its_own_row() {
        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Select);
        for c in "Mauve".chars() {
            dialog.type_char(c);
        }
        // The field replaces `Type something.` where it stood, so the text is an edit of that row.
        assert_eq!(dialog.lines()[6], "\u{276f} 3. Mauve\u{258f}");
        // The footer advertises the field's verbs, not the list's.
        assert_eq!(dialog.footer(), "Enter to answer \u{b7} Esc to go back");
    }

    #[test]
    fn an_empty_enter_does_nothing_and_keeps_the_field_open() {
        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Select);
        // The #899 stall: before this, an empty field submitted an empty answer instantly.
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Continue);
        assert!(dialog.typing());
        // Whitespace alone is not an answer either.
        dialog.type_char(' ');
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Continue);
        assert!(dialog.typing());
    }

    #[test]
    fn esc_in_the_field_returns_to_the_list_instead_of_declining() {
        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Select);
        dialog.type_char('x');
        assert_eq!(dialog.apply(QuestionKey::Cancel), QuestionOutcome::Continue);
        assert!(!dialog.typing());
        // Back on the list, the row still carries the cursor and Esc now declines as always.
        assert_eq!(dialog.cursor.1, 2);
        assert_eq!(dialog.apply(QuestionKey::Cancel), QuestionOutcome::Declined);
    }

    #[test]
    fn backspace_deletes_and_an_empty_field_stays_open() {
        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Select);
        for c in "ab".chars() {
            dialog.type_char(c);
        }
        dialog.backspace();
        assert_eq!(dialog.lines()[6], "\u{276f} 3. a\u{258f}");
        // Over-deleting must not close the field.
        dialog.backspace();
        dialog.backspace();
        assert!(dialog.typing());
        assert_eq!(dialog.lines()[6], "\u{276f} 3. \u{258f}");
    }

    #[test]
    fn a_paste_lands_in_the_field_as_one_edit() {
        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Select);
        dialog.paste("two words");
        assert_eq!(dialog.lines()[6], "\u{276f} 3. two words\u{258f}");
        assert_eq!(
            dialog.apply(QuestionKey::Select),
            QuestionOutcome::FreeText {
                index: 0,
                text: "two words".into()
            }
        );
    }

    #[test]
    fn typing_on_a_single_question_submits_the_text_as_its_answer() {
        let mut dialog = single();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Select);
        for c in "Mauve".chars() {
            dialog.type_char(c);
        }
        assert_eq!(
            dialog.apply(QuestionKey::Select),
            QuestionOutcome::FreeText {
                index: 0,
                text: "Mauve".into()
            },
            "a lone question's typed answer is that question's answer"
        );
        assert!(!dialog.typing());
    }

    /// Two questions, so `multi` refers to question COUNT (not to multiSelect).
    fn two() -> QuestionDialog {
        QuestionDialog::from_questions(vec![
            DialogQuestion {
                question: "Which database?".into(),
                header: "Database".into(),
                options: vec![
                    choice("Postgres", "Relational"),
                    choice("SQLite", "Embedded"),
                ],
                multi_select: false,
            },
            DialogQuestion {
                question: "Which cache?".into(),
                header: "Cache".into(),
                options: vec![choice("Redis", "Networked"), choice("None", "Skip it")],
                multi_select: false,
            },
        ])
    }

    #[test]
    fn typing_in_a_multi_question_dialog_settles_it_and_advances() {
        let mut dialog = two();
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down); // onto "3. Type something."
        let _ = dialog.apply(QuestionKey::Select);
        dialog.paste("Postgres 12");
        // Not the end of the dialog: there is a second question behind this one.
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Continue);
        assert_eq!(dialog.cursor, (1, 0));
        assert!(!dialog.typing());
        // The text was recorded as question 0's answer, exactly as a chosen label would be.
        assert_eq!(dialog.selected[0], vec!["Postgres 12".to_string()]);
    }

    #[test]
    fn typing_on_the_last_of_several_questions_reports_them_all() {
        let mut dialog = two();
        let _ = dialog.apply(QuestionKey::Select); // choose Postgres on question 0
        let _ = dialog.apply(QuestionKey::Down);
        let _ = dialog.apply(QuestionKey::Down); // onto "3. Type something."
        let _ = dialog.apply(QuestionKey::Select);
        dialog.paste("no cache");
        assert_eq!(
            dialog.apply(QuestionKey::Select),
            QuestionOutcome::Answered {
                selections: vec![
                    ("Which database?".into(), vec!["Postgres".to_string()]),
                    ("Which cache?".into(), vec!["no cache".to_string()]),
                ]
            }
        );
    }

    #[test]
    fn chat_about_this_reports_discuss() {
        let mut dialog = single();
        for _ in 0..3 {
            // onto "4. Chat about this"
            let _ = dialog.apply(QuestionKey::Down);
        }
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Discuss);
    }

    #[test]
    fn a_character_with_no_field_open_is_ignored() {
        let mut dialog = single();
        dialog.type_char('x');
        assert_eq!(dialog.lines()[2], "\u{276f} 1. Red");
        assert!(!dialog.typing());
    }

    #[test]
    fn the_cursor_cannot_leave_the_option_list() {
        let mut dialog = single();
        for _ in 0..20 {
            let _ = dialog.apply(QuestionKey::Up);
        }
        assert_eq!(dialog.cursor.1, 0);
        for _ in 0..20 {
            let _ = dialog.apply(QuestionKey::Down);
        }
        // Four rows above: Red, Blue, Type something., Chat about this.
        assert_eq!(dialog.cursor.1, 3);
    }

    #[test]
    fn an_empty_question_list_declines_rather_than_hanging() {
        let mut dialog = QuestionDialog::from_questions(Vec::new());
        assert_eq!(dialog.apply(QuestionKey::Select), QuestionOutcome::Declined);
    }
}
