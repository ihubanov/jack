//! The `/rewind` picker (#232) — the `Ui::request_rewind` presentation.
//!
//! This is a **view type owned by jack-tui**, per the cross-agent seam pinned 2026-10-18:
//! `jack-core` owns the per-turn checkpoint list, `jack-tools` owns the file-history store (which
//! supplies `files` plus the `untracked` set), and the picker owns **only the UI**. The picker
//! **returns the choice**; it does not restore anything itself. Applying the two halves — the code
//! (jack-tools) and the conversation transcript (jack-core) — is the caller's job.
//!
//! ## Untracked changes are REPORTED, never silently overwritten
//!
//! #232 acceptance: edits made **outside the edit tools** (a shell command, a `git checkout`, …)
//! are not in the file-history store, so a rewind cannot bring them back. The picker therefore
//! carries, **always on screen**, the note that such changes are untracked, and lists the paths the
//! store flagged — so the user is *told* what a rewind will discard rather than discovering it
//! afterward.
//!
//! There is no reference-captured `/rewind` UI to pin against (no `docs/spec/tui/*` page mentions
//! it), so the layout here is **Jack's own design**, unlike the byte-for-byte permission dialog.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The part of a session a rewind restores.
///
/// The two halves are applied in different crates (the seam note): `Code` is the file-history
/// restore in `jack-tools`; `Conversation` is the transcript restore in `jack-core`; `Both` is the
/// two together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RewindScope {
    /// Restore the working tree from the file-history store (`jack-tools`).
    Code,
    /// Restore the conversation transcript (`jack-core`).
    Conversation,
    /// Restore both.
    Both,
}

/// One restorable checkpoint, as the picker renders it — the shape `jack-tools`' store publishes.
///
/// `files` are the tracked files captured at the turn; `untracked` are paths the store flagged as
/// changed **outside** the edit tools (shell/git) and therefore **not** restorable — reported, not
/// silently overwritten.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    /// The turn this checkpoint was taken at (monotonic within the session).
    pub turn_index: u64,
    /// A short human summary of the turn, e.g. `"fix the parser"`.
    pub label: String,
    /// Tracked files captured at this checkpoint.
    pub files: Vec<PathBuf>,
    /// Paths changed outside the edit tools — flagged, and reported by the picker.
    #[serde(default)]
    pub untracked: Vec<PathBuf>,
}

/// What the picker returned: which checkpoint to restore (and over what scope), or nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RewindChoice {
    /// Restore `checkpoint` — an index into the slice handed to [`crate::Ui::request_rewind`].
    Restore {
        /// Index of the chosen checkpoint in the list the picker was given.
        checkpoint: usize,
        /// Which half(s) to restore.
        scope: RewindScope,
    },
    /// Do nothing — the fail-safe default when no choice was made.
    Cancel,
}

/// The note the picker must keep on screen (#232 acceptance).
pub const UNTRACKED_NOTE: &str =
    "Changes made outside the edit tools (shell/git) are untracked and cannot be restored.";

/// The rendered rewind picker, built from the checkpoint list.
///
/// `lines_with_cursor()` is the exact frame content (for drawing); `resolve()` maps a chosen option
/// to the [`RewindChoice`] the caller gets back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RewindDialog {
    /// Header line, e.g. `Rewind to a checkpoint`.
    pub header: String,
    /// The checkpoints offered, in order (option `1..=n`).
    pub checkpoints: Vec<Checkpoint>,
    /// The untracked-changes note, always present on screen.
    pub note: String,
    /// Footer keybinding hint.
    pub footer: String,
}

impl RewindDialog {
    /// Build the picker for `checkpoints`.
    #[must_use]
    pub fn from_checkpoints(checkpoints: &[Checkpoint]) -> Self {
        Self {
            header: "Rewind to a checkpoint".to_string(),
            checkpoints: checkpoints.to_vec(),
            note: UNTRACKED_NOTE.to_string(),
            footer: "Enter to restore \u{b7} Esc to cancel".to_string(),
        }
    }

    /// The union of the checkpoints' untracked paths, de-duplicated and sorted — the paths a rewind
    /// cannot restore. Empty when nothing was changed outside the edit tools.
    #[must_use]
    pub fn untracked_paths(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for ck in &self.checkpoints {
            for p in &ck.untracked {
                if !out.contains(p) {
                    out.push(p.clone());
                }
            }
        }
        out.sort();
        out
    }

    /// The numbered checkpoint options, in order (index `1..=n`).
    #[must_use]
    pub fn options(&self) -> Vec<String> {
        self.checkpoints
            .iter()
            .enumerate()
            .map(|(i, ck)| format!("{}. turn {} \u{2014} {}", i + 1, ck.turn_index, ck.label))
            .collect()
    }

    /// The options with a `❯` cursor on `selected` (1-based); `selected == 0` highlights nothing.
    #[must_use]
    pub fn options_with_cursor(&self, selected: usize) -> Vec<String> {
        self.options()
            .into_iter()
            .enumerate()
            .map(|(i, o)| {
                if i + 1 == selected {
                    format!("\u{276f} {o}")
                } else {
                    format!("  {o}")
                }
            })
            .collect()
    }

    /// The frame content with no row highlighted (the canonical form, for assertions).
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.lines_with_cursor(0)
    }

    /// The frame content with the `❯` cursor on `selected` (for drawing) — header, the numbered
    /// checkpoints, the untracked note, the untracked paths, and the footer.
    #[must_use]
    pub fn lines_with_cursor(&self, selected: usize) -> Vec<String> {
        let mut out = vec![self.header.clone(), String::new()];
        let opts = self.options_with_cursor(selected);
        if opts.is_empty() {
            out.push("(no checkpoints yet)".to_string());
        } else {
            out.push("Checkpoints:".to_string());
            out.extend(opts);
        }
        out.push(String::new());
        // The note is drawn unconditionally — #232 acceptance requires it always on screen.
        out.push(self.note.clone());
        let untracked = self.untracked_paths();
        if !untracked.is_empty() {
            out.push(format!(
                "Untracked (changed outside the edit tools): {} file(s)",
                untracked.len()
            ));
            for p in &untracked {
                out.push(format!("  {}", p.display()));
            }
        }
        out.push(String::new());
        out.push(self.footer.clone());
        out
    }

    /// Map a chosen option (1-based) to the choice the caller receives.
    ///
    /// A valid checkpoint restores it over [`RewindScope::Both`]; anything else — no selection, an
    /// out-of-range row, or cancelling — is [`RewindChoice::Cancel`] (fail-safe).
    #[must_use]
    pub fn resolve(&self, selected: usize) -> RewindChoice {
        if (1..=self.checkpoints.len()).contains(&selected) {
            RewindChoice::Restore {
                checkpoint: selected - 1,
                scope: RewindScope::Both,
            }
        } else {
            RewindChoice::Cancel
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ck(turn: u64, label: &str, untracked: &[&str]) -> Checkpoint {
        Checkpoint {
            turn_index: turn,
            label: label.to_string(),
            files: vec![PathBuf::from(format!("/w/f{turn}.rs"))],
            untracked: untracked.iter().map(PathBuf::from).collect(),
        }
    }

    #[test]
    fn the_untracked_note_is_on_screen_even_with_no_checkpoints() {
        let d = RewindDialog::from_checkpoints(&[]);
        let lines = d.lines();
        assert!(
            lines.iter().any(|l| l == UNTRACKED_NOTE),
            "the untracked note must always be on screen: {lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("no checkpoints yet")));
    }

    #[test]
    fn the_untracked_note_is_on_screen_with_checkpoints() {
        let d = RewindDialog::from_checkpoints(&[ck(1, "first", &[])]);
        assert!(d.lines().iter().any(|l| l == UNTRACKED_NOTE));
    }

    #[test]
    fn untracked_paths_are_reported_not_hidden() {
        let d = RewindDialog::from_checkpoints(&[
            ck(1, "first", &["/w/shell-edited.txt"]),
            ck(2, "second", &["/w/git-reset.txt"]),
        ]);
        let lines = d.lines();
        assert!(
            lines.iter().any(|l| l.contains("Untracked")),
            "an untracked heading is reported: {lines:?}"
        );
        assert!(lines.iter().any(|l| l.contains("/w/shell-edited.txt")));
        assert!(lines.iter().any(|l| l.contains("/w/git-reset.txt")));
        // The count line names the number of untracked files.
        assert!(lines.iter().any(|l| l.contains("2 file(s)")));
    }

    #[test]
    fn untracked_paths_are_deduped_and_sorted() {
        let d = RewindDialog::from_checkpoints(&[
            ck(1, "a", &["/w/z.txt", "/w/a.txt"]),
            ck(2, "b", &["/w/a.txt"]),
        ]);
        assert_eq!(
            d.untracked_paths(),
            vec![PathBuf::from("/w/a.txt"), PathBuf::from("/w/z.txt")]
        );
    }

    #[test]
    fn options_are_numbered_from_one() {
        let d = RewindDialog::from_checkpoints(&[ck(7, "fix parser", &[]), ck(8, "add test", &[])]);
        assert_eq!(
            d.options(),
            vec![
                "1. turn 7 \u{2014} fix parser",
                "2. turn 8 \u{2014} add test",
            ]
        );
    }

    #[test]
    fn resolve_maps_a_valid_row_to_restore_both_and_anything_else_to_cancel() {
        let d = RewindDialog::from_checkpoints(&[ck(1, "a", &[]), ck(2, "b", &[])]);
        assert_eq!(
            d.resolve(1),
            RewindChoice::Restore {
                checkpoint: 0,
                scope: RewindScope::Both
            }
        );
        assert_eq!(
            d.resolve(2),
            RewindChoice::Restore {
                checkpoint: 1,
                scope: RewindScope::Both
            }
        );
        // No selection and out-of-range rows are all fail-safe cancels.
        assert_eq!(d.resolve(0), RewindChoice::Cancel);
        assert_eq!(d.resolve(3), RewindChoice::Cancel);
        assert_eq!(d.resolve(9), RewindChoice::Cancel);
    }

    #[test]
    fn the_cursor_lands_on_the_selected_row() {
        let d = RewindDialog::from_checkpoints(&[ck(1, "a", &[]), ck(2, "b", &[])]);
        let opts = d.options_with_cursor(2);
        assert_eq!(opts[0], "  1. turn 1 \u{2014} a");
        assert_eq!(opts[1], "\u{276f} 2. turn 2 \u{2014} b");
        // selected == 0 highlights nothing (the `lines()` form).
        assert!(d.options_with_cursor(0).iter().all(|o| o.starts_with("  ")));
    }

    #[test]
    fn n_arrow_keys_then_enter_restores_the_nth_checkpoint() {
        let d = RewindDialog::from_checkpoints(&[ck(1, "a", &[]), ck(2, "b", &[])]);
        assert_eq!(
            d.resolve(2),
            RewindChoice::Restore {
                checkpoint: 1,
                scope: RewindScope::Both
            }
        );
    }
}
