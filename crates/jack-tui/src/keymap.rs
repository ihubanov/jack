//! Keybindings (issue #77) — the key → intent map.
//!
//! ## What is observed, and what is operator-specified
//!
//! `docs/spec/tui/interactive.md` §6 pins the bindings that were **observed**; those are reproduced
//! verbatim. The interrupt/exit keys are **not** in that observed set — they are pinned instead by
//! `docs/TUI_ARCHITECTURE_SPEC.md` **§9.5** (interrupt `Esc`, exit `Ctrl-C`×2 / `Ctrl-D`) and **§10**
//! (the action-table defaults), which is an **operator-specified** source, not a guess.
//!
//! **Observed** (§6, plus the PTY capture that established the composer):
//! - On the **permission dialog** (§5/§5.1 footer): `Esc` = cancel, `Tab` = amend,
//!   `shift+tab` = the "allow all edits this session" option, `ctrl+e` = explain;
//!   `Enter` confirms the `❯`-selected option.
//! - On the **onboarding** screen (§2): `ctrl+t` toggles the syntax theme.
//! - The **composer**: `Enter` submits the typed prompt (established by the capture — a single
//!   `\r` submitted it; see the provenance row for #77).
//!
//! **Operator-specified** (`docs/TUI_ARCHITECTURE_SPEC.md` §9.5, §10):
//! - `Esc` (`app:cancelOrBack`/`app:interrupt`) — while a turn streams it aborts the in-flight
//!   turn (§9.5); the same intent as `Ctrl-C`'s interrupt.
//! - `Ctrl-C` (`app:interrupt`, §10 table) — interrupts a running turn; on an idle composer it is
//!   the **double-press to exit** (§9.5): first press hints, a second within ~800 ms exits.
//! - `Ctrl-D` (`app:exit`, §10 table) — exits on an **empty** composer only (§9.5).
//! - `Ctrl-Q` — a quit key; it resolves to the **same** exit intent as `/quit`, `Ctrl-D` and the
//!   `Ctrl-C` double-press (§10: one action table, one exit).
//!
//! There is **no** longer a "held / not invented" arm: the binding exists and is pinned. Do not
//! re-add a comment claiming these keys were unobserved next to a binding that now exists.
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
    /// Ctrl+C — interrupt a running turn (§9.5/§10); double-press to exit on an idle composer.
    CtrlC,
    /// Ctrl+D — exit on an empty composer (§9.5/§10).
    CtrlD,
    /// Ctrl+Q — a quit key; the same exit intent as `/quit` (§10 action table).
    CtrlQ,
    /// Ctrl+O — toggle the full-screen transcript scrollback view (**T-44**).
    CtrlO,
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
    /// `Esc` / `Ctrl-C` — interrupt the running turn (§9.5); on an idle composer `Ctrl-C` is the
    /// double-press-to-exit hint, and `Esc` is `app:cancelOrBack` (§10).
    Interrupt,
    /// `Ctrl-D` / `Ctrl-Q` — the exit intent (§9.5/§10); `Ctrl-D` only on an empty composer.
    Exit,
    /// `shift+tab` — cycle the interactive permission mode (**T-40**).
    CycleMode,
    /// `Ctrl-O` — toggle the full-screen transcript scrollback view (**T-44**).
    ToggleTranscript,
}

/// The interactive permission modes that have a **real engine meaning** in Jack today (**T-40**).
///
/// The observed mode set is `acceptEdits · bypassPermissions · default · dontAsk · plan`
/// (`docs/spec/perm/permission-model.md` §1), but only two map to behaviour here: `default`
/// consults the ruleset (e.g. `JACK_PERM_DENY`) and `bypassPermissions` is allow-all — the same
/// posture `--no-guardrails` produces. `shift+tab` cycles between them. The other three are
/// deliberately **excluded**: they are not wired to the engine, so binding a key to them would
/// only relabel a mode with no effect — the dead-key class the status row bans (#145/T-50). Full
/// mode enforcement is #75's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermMode {
    /// `default` — the ruleset decides.
    Default,
    /// `bypassPermissions` — allow-all; the most permissive mode.
    BypassPermissions,
}

impl PermMode {
    /// The other mode — what `shift+tab` cycles to.
    #[must_use]
    pub fn cycle(self) -> Self {
        match self {
            Self::Default => Self::BypassPermissions,
            Self::BypassPermissions => Self::Default,
        }
    }

    /// The mode for a bypass flag: `true` ⇒ [`PermMode::BypassPermissions`].
    #[must_use]
    pub fn from_bypass(bypass: bool) -> Self {
        if bypass {
            Self::BypassPermissions
        } else {
            Self::Default
        }
    }

    /// Whether this mode bypasses every permission check.
    #[must_use]
    pub fn bypass(self) -> bool {
        matches!(self, Self::BypassPermissions)
    }

    /// The composer indicator's label for this mode.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::BypassPermissions => "bypass",
        }
    }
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
        // T-38: while a dialog is OPEN, `Ctrl-C` answers **no** rather than killing the app — the
        // same intent as `Esc` (deny/cancel), so the one keymap owns both (spec §8.1).
        Key::CtrlC => Some(DialogKey::Cancel),
        // Not dialog bindings — the other interrupt/exit keys (§9.5/§10) are composer/global, not
        // dialog: `Ctrl-T`/`Ctrl-D`/`Ctrl-Q`/`Ctrl-O` do nothing while a dialog is up.
        Key::CtrlT | Key::CtrlD | Key::CtrlQ | Key::CtrlO => None,
    }
}

/// Map a key to its **composer** intent, or `None` if it is not a composer binding.
///
/// `Enter` submits; `Esc`/`Ctrl-C` interrupt (§9.5); `Ctrl-D`/`Ctrl-Q` are the exit intent
/// (§9.5/§10). The **double-press** timing around `Ctrl-C` and the "empty composer" condition on
/// `Ctrl-D` are policy applied by the UI loop — this map is pure.
#[must_use]
pub fn composer_key(key: Key) -> Option<ComposerKey> {
    match key {
        Key::Enter => Some(ComposerKey::Submit),
        Key::Esc | Key::CtrlC => Some(ComposerKey::Interrupt),
        Key::CtrlD | Key::CtrlQ => Some(ComposerKey::Exit),
        // T-40: shift+tab cycles the permission mode. Plain `Tab` is the DROPDOWN completion
        // (T-54), routed through `MenuKey` while the menu is open, so it is not a composer binding.
        Key::ShiftTab => Some(ComposerKey::CycleMode),
        // T-44: ctrl+o toggles the full-screen transcript scrollback view.
        Key::CtrlO => Some(ComposerKey::ToggleTranscript),
        Key::Tab | Key::CtrlT | Key::CtrlE => None,
    }
}

/// The composer's live key bindings as `(hint, what it does)` — the **single table** the idle
/// status row derives its hints from, so a hint can never advertise a key that does nothing (T-50;
/// the #145 defect class, where the footer named a control that was never wired).
///
/// Keep in step with the composer match in `spawn_key_reader` — that is the point of one table.
pub const COMPOSER_HINTS: &[(&str, &str)] = &[
    ("\u{2191}\u{2193}", "scroll"),
    ("/", "cmds"),
    ("\u{21e5}", "complete"),
    ("^C", "cancel"),
    ("^D", "exit"),
];

/// The idle status-row hint line, derived from [`COMPOSER_HINTS`].
#[must_use]
pub fn composer_hints() -> String {
    COMPOSER_HINTS
        .iter()
        .map(|(key, what)| format!("{key} {what}"))
        .collect::<Vec<_>>()
        .join(" \u{b7} ")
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

    /// T-40: `shift+tab` cycles the permission mode on the composer. Plain `Tab` is the dropdown's
    /// completion (T-54), so it must stay unbound here.
    #[test]
    fn shift_tab_cycles_the_permission_mode() {
        assert_eq!(composer_key(Key::ShiftTab), Some(ComposerKey::CycleMode));
        assert_eq!(composer_key(Key::Tab), None);
    }

    /// T-40: the cycle moves between exactly the two modes that have a real engine meaning, and
    /// `from_bypass` round-trips so the indicator is derived from the engine's own flag.
    #[test]
    fn perm_mode_cycles_between_the_two_wired_modes() {
        assert_eq!(PermMode::Default.cycle(), PermMode::BypassPermissions);
        assert_eq!(PermMode::BypassPermissions.cycle(), PermMode::Default);
        assert_eq!(PermMode::Default.label(), "default");
        assert_eq!(PermMode::BypassPermissions.label(), "bypass");
        assert!(!PermMode::Default.bypass());
        assert!(PermMode::BypassPermissions.bypass());
        assert_eq!(PermMode::from_bypass(true), PermMode::BypassPermissions);
        assert_eq!(PermMode::from_bypass(false), PermMode::Default);
    }

    #[test]
    fn ctrl_t_toggles_the_theme() {
        assert!(toggles_theme(Key::CtrlT));
        assert!(!toggles_theme(Key::Enter));
    }

    /// T-44: `ctrl+o` is the full-screen transcript-scrollback toggle on the composer, and — like
    /// the other composer/global keys — it is **not** a dialog binding (a dialog owns the keyboard
    /// while it is open).
    #[test]
    fn ctrl_o_toggles_the_transcript_screen() {
        assert_eq!(
            composer_key(Key::CtrlO),
            Some(ComposerKey::ToggleTranscript)
        );
        assert_eq!(dialog_key(Key::CtrlO), None);
    }

    /// The interrupt/exit bindings are **operator-specified** (`TUI_ARCHITECTURE_SPEC` §9.5/§10),
    /// not unobserved: `Esc`/`Ctrl-C` interrupt, `Ctrl-D`/`Ctrl-Q` exit. This replaces the old
    /// `unobserved_bindings_are_held_not_invented` test, which asserted those keys mapped to
    /// `None` — true only while the binding was believed unobserved.
    #[test]
    fn operator_specified_interrupt_and_exit_bindings_are_mapped() {
        assert_eq!(composer_key(Key::Esc), Some(ComposerKey::Interrupt));
        assert_eq!(composer_key(Key::CtrlC), Some(ComposerKey::Interrupt));
        assert_eq!(composer_key(Key::CtrlD), Some(ComposerKey::Exit));
        assert_eq!(composer_key(Key::CtrlQ), Some(ComposerKey::Exit));
        // They are composer/global bindings, never dialog ones — except `Ctrl-C` (T-38): while a
        // dialog is open it answers `no` (the `Esc`/Cancel intent) instead of killing the app.
        assert_eq!(dialog_key(Key::CtrlC), Some(DialogKey::Cancel));
        assert_eq!(dialog_key(Key::CtrlD), None);
        assert_eq!(dialog_key(Key::CtrlQ), None);
    }
}
