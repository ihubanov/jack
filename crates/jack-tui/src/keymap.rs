//! Keybindings (issue #77) — the **observed** key → intent map.
//!
//! ## What is observed, and what is held
//!
//! `docs/spec/tui/interactive.md` §6 is explicit that the keybindings are only **partially**
//! observed. This module reproduces exactly the keys that were seen, and returns `None` for
//! the rest rather than guessing:
//!
//! **Observed** (§6, plus the PTY capture that established the composer):
//! - On the **permission dialog** (§5/§5.1 footer): `Esc` = cancel, `Tab` = amend,
//!   `shift+tab` = the "allow all edits this session" option, `ctrl+e` = explain;
//!   `Enter` confirms the `❯`-selected option.
//! - On the **onboarding** screen (§2): `ctrl+t` toggles the syntax theme.
//! - The **composer**: `Enter` submits the typed prompt (established by the capture — a single
//!   `\r` submitted it; see the provenance row for #77).
//!
//! **Held — not observed** (§6 does not pin them): `Ctrl-C` interrupt and a quit key. `#77`'s
//! title names them, but no observation established their binding, so they are **not invented**
//! here — [`Key::CtrlC`] and [`Key::CtrlQ`] map to `None` with a note.
//!
//! The module is pure: it depends on nothing but `std`, so it is compiled and tested in the
//! default build (no `tui` feature needed).

/// A key as far as this map cares about it. Ordinary text input is not a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    /// Return / Enter.
    Enter,
    /// Escape.
    Esc,
    /// Tab.
    Tab,
    /// Shift+Tab (back-tab) — the "allow all edits this session" option on the dialog.
    ShiftTab,
    /// Ctrl+T — toggles the onboarding syntax theme.
    CtrlT,
    /// Ctrl+E — "explain" on the plain-Bash dialog footer.
    CtrlE,
    /// Ctrl+C — **binding not observed** (see module docs); maps to `None`.
    CtrlC,
    /// Ctrl+Q — **binding not observed**; maps to `None`.
    CtrlQ,
}

/// What a key means while the **permission dialog** is open (spec §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKey {
    /// `Enter` — confirm the `❯`-selected option (§5.1 footer: "Enter confirms the selected option").
    Confirm,
    /// `Esc` — cancel (deny).
    Cancel,
    /// `Tab` — amend the proposed action before deciding.
    Amend,
    /// `shift+tab` — jump to the allow-always option (§5 "shift+tab").
    AllowAlways,
    /// `ctrl+e` — explain the command (Bash footer).
    Explain,
}

/// What a key means on the **composer**.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerKey {
    /// `Enter` — submit the typed prompt.
    Submit,
}

/// Map a key to its **permission-dialog** intent (spec §6), or `None` if the key is not a
/// dialog binding.
#[must_use]
pub fn dialog_key(key: Key) -> Option<DialogKey> {
    match key {
        Key::Enter => Some(DialogKey::Confirm),
        Key::Esc => Some(DialogKey::Cancel),
        Key::Tab => Some(DialogKey::Amend),
        Key::ShiftTab => Some(DialogKey::AllowAlways),
        Key::CtrlE => Some(DialogKey::Explain),
        // Not dialog bindings — and Ctrl-C/Ctrl-Q are held (unobserved), not invented.
        Key::CtrlT | Key::CtrlC | Key::CtrlQ => None,
    }
}

/// Map a key to its **composer** intent, or `None` if it is not a composer binding.
///
/// Only `Enter`-to-submit was observed; every other key (`Ctrl-C` interrupt, a quit key) is
/// **held** — it returns `None` rather than an invented binding.
#[must_use]
pub fn composer_key(key: Key) -> Option<ComposerKey> {
    match key {
        Key::Enter => Some(ComposerKey::Submit),
        _ => None,
    }
}

/// The onboarding syntax-theme toggle (§2): `ctrl+t`. Returns `true` for that key.
#[must_use]
pub fn toggles_theme(key: Key) -> bool {
    matches!(key, Key::CtrlT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_keys_match_spec_section_6() {
        assert_eq!(dialog_key(Key::Enter), Some(DialogKey::Confirm));
        assert_eq!(dialog_key(Key::Esc), Some(DialogKey::Cancel));
        assert_eq!(dialog_key(Key::Tab), Some(DialogKey::Amend));
        assert_eq!(dialog_key(Key::ShiftTab), Some(DialogKey::AllowAlways));
        assert_eq!(dialog_key(Key::CtrlE), Some(DialogKey::Explain));
    }

    #[test]
    fn composer_enter_submits() {
        assert_eq!(composer_key(Key::Enter), Some(ComposerKey::Submit));
    }

    #[test]
    fn ctrl_t_toggles_the_theme() {
        assert!(toggles_theme(Key::CtrlT));
        assert!(!toggles_theme(Key::Enter));
    }

    /// Held bindings: Ctrl-C interrupt and Ctrl-Q quit were **not** observed, so they map to
    /// nothing (no invented binding).
    #[test]
    fn unobserved_bindings_are_held_not_invented() {
        assert_eq!(dialog_key(Key::CtrlC), None);
        assert_eq!(dialog_key(Key::CtrlQ), None);
        assert_eq!(composer_key(Key::CtrlC), None);
        assert_eq!(composer_key(Key::CtrlQ), None);
    }
}
