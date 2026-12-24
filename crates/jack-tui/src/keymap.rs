//! Keybindings (issue #77, T-49) — the key → action table, per context.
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
//! **Jack's own, added with the feature it serves:** `Ctrl-K` stops the sub-agents deliberately
//! left running in the background (#371). It is not a reference binding — the turn's own
//! interrupt (`Esc`/`Ctrl-C`) never kills a *background* child by design (`AGENTIC_HARNESS_SPEC`
//! §11.1), so that detached task needs a stop of its own. It occupies an otherwise unbound Ctrl
//! key and cannot collide with the interrupt/exit family.
//!
//! ## The table and its overrides (T-49)
//!
//! [`Keymap`] is the **one** table: [`Keymap::defaults`] reproduces the pinned bindings above, and a
//! session may start from [`Keymap::defaults`] with user overrides merged over it (`keybindings` in
//! the layered settings — see `crates/jack-cli/src/keybindings.rs`). The action an override changes
//! is a **behaviour**; overrides move *which key* fires it, never what it does. That is deliberate:
//! `Ctrl-D`'s empty-composer condition and `Ctrl-C`'s double-press timing are separate actions
//! ([`ComposerKey::ExitIfEmpty`], [`ComposerKey::InterruptExit`]) from the unconditional
//! [`ComposerKey::Exit`], so rebinding can never silently change the policy.
//!
//! The idle status-row hints are derived from the **same live table** ([`Keymap::composer_hints`]),
//! so a rebound key shows its new binding in the footer — a hint can never advertise a dead key
//! (T-50; the #145 defect class).
//!
//! The module is pure: it depends on nothing but `std`, so it is compiled and tested in the
//! default build (no `tui` feature needed).

/// The physical keys this map can bind. Ordinary text is not a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCode {
    /// Return / Enter.
    Enter,
    /// Escape.
    Esc,
    /// Tab.
    Tab,
    /// Arrow up (#387).
    Up,
    /// Arrow down (#387).
    Down,
    /// Arrow left — the caret motion while editing (T-48).
    Left,
    /// Arrow right — the caret motion while editing (T-48).
    Right,
    /// Home — start of the line while editing, top of the transcript while reading (T-48).
    Home,
    /// End — end of the line while editing, tail of the transcript while reading (T-48).
    End,
    /// Page up — a page of transcript scrollback (T-48).
    PageUp,
    /// Page down — a page of transcript scrollback (T-48).
    PageDown,
    /// Backspace — delete the character before the caret (T-48).
    Backspace,
    /// Delete — delete the character under the caret (T-48).
    Delete,
    /// A character key, with the modifiers on [`Key`] deciding what it means.
    Char(char),
}

/// A key as far as this map cares about it: a code plus its modifiers.
///
/// A **struct** (not a closed enum) so a user override can bind any character key —
/// `ctrl+x`, `alt+j` — without the map having to enumerate every possibility in advance. The
/// pinned defaults live as associated constants ([`Key::ENTER`], [`Key::CTRL_C`], …).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Key {
    /// The physical key.
    pub code: KeyCode,
    /// Control modifier.
    pub ctrl: bool,
    /// Alt / meta modifier.
    pub alt: bool,
    /// Shift modifier. Meaningful on [`KeyCode::Tab`] (`shift+tab`) and on the arrows (`shift+↑` /
    /// `shift+↓`, the #387 agent cycle); character keys carry their case instead, which is how
    /// terminals report them.
    pub shift: bool,
}

impl Key {
    /// Return / Enter.
    pub const ENTER: Self = Self::plain(KeyCode::Enter);
    /// Escape.
    pub const ESC: Self = Self::plain(KeyCode::Esc);
    /// Tab.
    pub const TAB: Self = Self::plain(KeyCode::Tab);
    /// Shift+Tab (back-tab) — the "allow all edits this session" option on the dialog.
    pub const SHIFT_TAB: Self = Self {
        code: KeyCode::Tab,
        ctrl: false,
        alt: false,
        shift: true,
    };
    /// Shift+Up — the previous agent view / back to main (#387).
    pub const SHIFT_UP: Self = Self {
        code: KeyCode::Up,
        ctrl: false,
        alt: false,
        shift: true,
    };
    /// Shift+Down — the next agent view (#387).
    pub const SHIFT_DOWN: Self = Self {
        code: KeyCode::Down,
        ctrl: false,
        alt: false,
        shift: true,
    };
    /// Ctrl+Up — the **alternate** previous-agent chord (#387 live shape). A terminal that drops
    /// `shift` from an arrow (or a multiplexer that claims it) still sends `CSI 1;5A` for this, so
    /// the view stays reachable; it is a second binding on the same action, never a new action.
    pub const CTRL_UP: Self = Self {
        code: KeyCode::Up,
        ctrl: true,
        alt: false,
        shift: false,
    };
    /// Ctrl+Down — the alternate next-agent chord (#387 live shape); see [`Key::CTRL_UP`].
    pub const CTRL_DOWN: Self = Self {
        code: KeyCode::Down,
        ctrl: true,
        alt: false,
        shift: false,
    };
    /// Alt+Enter — the MULTILINE newline on terminals without the keyboard-enhancement protocol
    /// (#740).
    ///
    /// `shift+Enter` is only distinguishable when the terminal speaks CSI-u, which has to be pushed
    /// blind at startup and which many common terminals ignore. A legacy terminal sends ESC CR for
    /// Alt+Enter, and crossterm turns that into `Enter` carrying the ALT modifier — so this chord
    /// reaches the composer without any protocol negotiation. That is why the issue asks for it.
    pub const ALT_ENTER: Self = Self {
        code: KeyCode::Enter,
        ctrl: false,
        alt: true,
        shift: false,
    };
    /// Ctrl+J — the other newline the wire can distinguish (#740).
    ///
    /// A bare LF is `0x0A`, which is also `ctrl+j`; in raw mode crossterm reports it as
    /// `Char('j')` + CONTROL rather than as Enter (`event/sys/unix/parse.rs`, upstream #371), so it
    /// is a usable newline that can never be confused with a CR submit.
    pub const CTRL_J: Self = Self::ctrl_char('j');
    /// Arrow up — scroll back one line while reading, previous history entry while editing
    /// (T-48: the split is the ACTION's policy, so a rebind moves the key, never the policy).
    pub const UP: Self = Self::plain(KeyCode::Up);
    /// Arrow down — scroll forward one line while reading, next history entry while editing.
    pub const DOWN: Self = Self::plain(KeyCode::Down);
    /// Arrow left — one caret position left (#289, T-48).
    pub const LEFT: Self = Self::plain(KeyCode::Left);
    /// Arrow right — one caret position right (#289, T-48).
    pub const RIGHT: Self = Self::plain(KeyCode::Right);
    /// Ctrl+Left — one WORD left (#289, T-48).
    pub const CTRL_LEFT: Self = Self {
        code: KeyCode::Left,
        ctrl: true,
        alt: false,
        shift: false,
    };
    /// Ctrl+Right — one WORD right (#289, T-48).
    pub const CTRL_RIGHT: Self = Self {
        code: KeyCode::Right,
        ctrl: true,
        alt: false,
        shift: false,
    };
    /// Home — start of the caret's line while editing; top of the transcript while empty.
    pub const HOME: Self = Self::plain(KeyCode::Home);
    /// End — end of the caret's line while editing; tail of the transcript while empty.
    pub const END: Self = Self::plain(KeyCode::End);
    /// Ctrl+End — the live tail from anywhere, even mid-edit (#343, T-48).
    pub const CTRL_END: Self = Self {
        code: KeyCode::End,
        ctrl: true,
        alt: false,
        shift: false,
    };
    /// Page up — a page of transcript scrollback (#215, T-48).
    pub const PAGE_UP: Self = Self::plain(KeyCode::PageUp);
    /// Page down — a page of transcript scrollback (#215, T-48).
    pub const PAGE_DOWN: Self = Self::plain(KeyCode::PageDown);
    /// Backspace — delete before the caret (#289, T-48).
    pub const BACKSPACE: Self = Self::plain(KeyCode::Backspace);
    /// Alt+Backspace — delete the word before the caret (#771).
    ///
    /// The chord a terminal sends for readline's `unix-word-rubout` on the Esc-prefixed path, so it
    /// is the second binding of the action `Ctrl-W` carries; the issue asks for it "if unbound", and
    /// nothing here claimed it.
    pub const ALT_BACKSPACE: Self = Self {
        code: KeyCode::Backspace,
        ctrl: false,
        alt: true,
        shift: false,
    };
    /// Delete — delete under the caret (#289, T-48).
    pub const DELETE: Self = Self::plain(KeyCode::Delete);
    /// Ctrl+A — the start of the caret's line (`beginning-of-line`), and the keystroke a
    /// herdr-web client presses to open the composer entry (#178, site 2 of 6).
    ///
    /// This is readline's `beginning-of-line`, not an entry toggle: readline's `Ctrl-A` was the
    /// one keystroke the herdr harness could rely on, and its pane-driving script presses it
    /// before typing. Binding it to a movement (instead of leaving it to the raw fall-through,
    /// which swallows every unbound ctrl character) is what makes the chord do the thing the
    /// convention already means, without inventing a second, Jack-only meaning for it.
    ///
    /// At column 0 it is a no-op, so a reflex press on a fresh line surprises nobody.
    pub const CTRL_A: Self = Self::ctrl_char('a');
    /// Ctrl+C — interrupt a running turn (§9.5/§10); double-press to exit on an idle composer.
    pub const CTRL_C: Self = Self::ctrl_char('c');
    /// Ctrl+D — exit on an empty composer (§9.5/§10).
    pub const CTRL_D: Self = Self::ctrl_char('d');
    /// Ctrl+Q — a quit key; the same exit intent as `/quit` (§10 action table).
    pub const CTRL_Q: Self = Self::ctrl_char('q');
    /// Ctrl-V — attach the clipboard's image to this prompt (#740). Free in the composer: no
    /// other action claims it, and the reader's raw fall-through ignores an unbound ctrl letter.
    pub const CTRL_V: Self = Self::ctrl_char('v');
    /// Ctrl+Y — accept the pending `!`-command suggestion (#547).
    ///
    /// Free in the composer: no other action binds a `Ctrl-Y` and it is not on the
    /// `Ctrl-C`/`Ctrl-D` policy paths, so binding it here takes the chord from nothing.
    pub const CTRL_Y: Self = Self::ctrl_char('y');
    /// Ctrl+O — toggle the full-screen transcript scrollback view (**T-44**).
    pub const CTRL_O: Self = Self::ctrl_char('o');
    /// Ctrl+G — expand the last finished tool card's full output in a pager (#319).
    pub const CTRL_G: Self = Self::ctrl_char('g');
    /// Ctrl+F — the full-screen transcript in either mode; quiet mode gives Ctrl+O to one row.
    pub const CTRL_F: Self = Self::ctrl_char('f');
    /// Ctrl+R — collapse/expand the rendered thinking block (**T-24**).
    pub const CTRL_R: Self = Self::ctrl_char('r');
    /// Ctrl+T — toggles the onboarding syntax theme.
    pub const CTRL_T: Self = Self::ctrl_char('t');
    /// Ctrl+E — "explain" on the plain-Bash dialog footer.
    pub const CTRL_E: Self = Self::ctrl_char('e');
    /// Ctrl+K — stop the sub-agents left running in the background (#371).
    pub const CTRL_K: Self = Self::ctrl_char('k');
    /// Ctrl+P — expand/collapse the running child agents' raw tool calls (#472).
    ///
    /// The child panel is COMPACT by default — name, elapsed, tool count — because a busy child
    /// rewrites the pane several times a second and its raw command lines made the whole block
    /// flap. The commands are still wanted when the operator asks for them, so they live behind
    /// this key instead of being drawn unconditionally. `Ctrl-P` is free: the composer binds no
    /// other `Ctrl-P`, and the raw fall-through in the key reader ignores unbound ctrl letters.
    pub const CTRL_P: Self = Self::ctrl_char('p');
    /// Ctrl+B — open/close the live background-task list (#295 gap 2b).
    ///
    /// Free: no other composer action binds a `Ctrl-B`, it is not on the `Ctrl-C`/`Ctrl-D` policy
    /// paths, and the raw fall-through in the key reader ignores an unbound ctrl letter — so
    /// binding it here takes the chord away from nothing.
    pub const CTRL_B: Self = Self::ctrl_char('b');
    /// Ctrl+U — delete from the caret back to the start of its line (#530, readline's Ctrl-U).
    ///
    /// Free: no other composer action binds a `Ctrl-U`, it is not on the `Ctrl-C`/`Ctrl-D` policy
    /// paths (those are `InterruptExit` and `ExitIfEmpty`), and the raw fall-through in the key
    /// reader ignores an unbound ctrl letter — so binding it here takes the chord from nothing.
    /// `Ctrl-K` is the readline partner for kill-to-line-END and is **not** available: it stops the
    /// background sub-agents (#371). Only the line-start half is wired, and `/help` says so.
    pub const CTRL_U: Self = Self::ctrl_char('u');
    /// Ctrl+W — delete the word before the caret (#771, readline's `unix-word-rubout`).
    ///
    /// Free: no other composer action binds a `Ctrl-W`, it is not on the `Ctrl-C`/`Ctrl-D` policy
    /// paths, and the raw fall-through in the key reader ignores an unbound ctrl letter — so
    /// binding it here takes the chord from nothing. Paired with [`Key::ALT_BACKSPACE`], which is
    /// what the same readline verb arrives as on a terminal's Esc path.
    pub const CTRL_W: Self = Self::ctrl_char('w');
    /// Ctrl+X — stop the row the open background-task list has selected (#617).
    ///
    /// Free: no other composer action binds a `Ctrl-X`, it is not on the `Ctrl-C`/`Ctrl-D` policy
    /// paths, and the raw fall-through in the key reader ignores an unbound ctrl letter — so
    /// binding it here takes the chord from nothing.
    pub const CTRL_X: Self = Self::ctrl_char('x');
    /// Ctrl+L — the full redraw (#745).
    ///
    /// Free: no other composer action binds a `Ctrl-L`, it is not on the `Ctrl-C`/`Ctrl-D` policy
    /// paths, and the raw fall-through in the key reader ignores an unbound ctrl letter — so
    /// binding it here takes the chord from nothing. It is the one chord every terminal operator
    /// already reaches for when the screen is garbled, and Jack had no redraw key at all: the
    /// frame was cleared once at startup and never again. Its action therefore does both halves
    /// of what the convention means — erase the terminal, then re-assert raw mode — because a
    /// garbled screen is often the SYMPTOM of a mode change, not just of stray bytes (#745).
    pub const CTRL_L: Self = Self::ctrl_char('l');
    /// Ctrl+Shift+C — copy the last answer's SOURCE to the clipboard (#550).
    ///
    /// Deliberately a SHIFTED chord: a legacy (non-CSI-u) terminal reports `ctrl+shift+c` as a bare
    /// `0x03`, so on such a terminal this binding simply never matches and `Ctrl-C` keeps its
    /// interrupt meaning — the chord can never steal the interrupt policy key. Where the terminal
    /// does honour the keyboard-enhancement protocol the two are distinguishable, and the operator
    /// gets the conventional copy chord.
    pub const CTRL_SHIFT_C: Self = Self {
        code: KeyCode::Char('c'),
        ctrl: true,
        alt: false,
        shift: true,
    };

    const fn plain(code: KeyCode) -> Self {
        Self {
            code,
            ctrl: false,
            alt: false,
            shift: false,
        }
    }

    const fn ctrl_char(c: char) -> Self {
        Self {
            code: KeyCode::Char(c),
            ctrl: true,
            alt: false,
            shift: false,
        }
    }

    /// Parse a binding as written in settings: `enter`, `esc`, `tab`, `shift+tab`, `ctrl+c`,
    /// `alt+j`, or a bare character (`x`). Case-insensitive for named keys and for a character
    /// carrying `ctrl`/`alt` (terminals report `ctrl+C` and `ctrl+c` alike); a bare character keeps
    /// its case, since `Shift` on a letter arrives as the capital.
    ///
    /// Returns `None` for anything else — an unknown key name, a bare character with `shift`
    /// (use the capital form), or an empty base.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut ctrl = false;
        let mut alt = false;
        let mut shift = false;
        let mut parts = text.split('+').map(str::trim);
        let base = parts.next_back()?;
        for modifier in parts {
            match modifier.to_ascii_lowercase().as_str() {
                "ctrl" | "control" => ctrl = true,
                "alt" | "meta" => alt = true,
                "shift" => shift = true,
                _ => return None,
            }
        }
        if base.is_empty() {
            return None;
        }
        let code = match base.to_ascii_lowercase().as_str() {
            "enter" | "return" => KeyCode::Enter,
            "esc" | "escape" => KeyCode::Esc,
            "tab" | "backtab" => KeyCode::Tab,
            "up" => KeyCode::Up,
            "down" => KeyCode::Down,
            // #289 (T-48): the caret and scrollback keys, so a settings override can reach the
            // edit/scroll cursors the same way it reaches every other action.
            "left" => KeyCode::Left,
            "right" => KeyCode::Right,
            "home" => KeyCode::Home,
            "end" => KeyCode::End,
            "pageup" | "page-up" => KeyCode::PageUp,
            "pagedown" | "page-down" => KeyCode::PageDown,
            "backspace" | "bsp" => KeyCode::Backspace,
            "delete" | "del" => KeyCode::Delete,
            _ => {
                let mut chars = base.chars();
                let c = chars.next()?;
                if chars.next().is_some() {
                    return None;
                }
                KeyCode::Char(if ctrl || alt {
                    c.to_ascii_lowercase()
                } else {
                    c
                })
            }
        };
        if shift && !matches!(code, KeyCode::Tab | KeyCode::Up | KeyCode::Down) {
            return None;
        }
        // `backtab` is the same binding as `shift+tab`.
        if base.eq_ignore_ascii_case("backtab") {
            shift = true;
        }
        Some(Self {
            code,
            ctrl,
            alt,
            shift,
        })
    }

    /// How a binding is written in the status-row hints (`^C`, `⇥`, `esc`, `enter`).
    #[must_use]
    pub fn label(self) -> String {
        match self.code {
            KeyCode::Enter if self.alt => "\u{2325}\u{23ce}".to_string(),
            KeyCode::Enter if !self.ctrl && !self.alt => "enter".to_string(),
            KeyCode::Esc if !self.ctrl && !self.alt => "esc".to_string(),
            KeyCode::Tab if self.shift => "shift+\u{21e5}".to_string(),
            KeyCode::Tab => "\u{21e5}".to_string(),
            KeyCode::Up if self.shift => "shift+\u{2191}".to_string(),
            KeyCode::Down if self.shift => "shift+\u{2193}".to_string(),
            // #387 live shape: a ctrl+arrow must not render as a bare arrow — the header would
            // then advertise a chord it cannot distinguish from the plain move.
            KeyCode::Up if self.ctrl => "ctrl+\u{2191}".to_string(),
            KeyCode::Down if self.ctrl => "ctrl+\u{2193}".to_string(),
            KeyCode::Up => "\u{2191}".to_string(),
            KeyCode::Down => "\u{2193}".to_string(),
            KeyCode::Left if self.ctrl => "ctrl+\u{2190}".to_string(),
            KeyCode::Right if self.ctrl => "ctrl+\u{2192}".to_string(),
            KeyCode::Left => "\u{2190}".to_string(),
            KeyCode::Right => "\u{2192}".to_string(),
            KeyCode::End if self.ctrl => "ctrl+end".to_string(),
            KeyCode::Home => "home".to_string(),
            KeyCode::End => "end".to_string(),
            KeyCode::PageUp => "pgup".to_string(),
            KeyCode::PageDown => "pgdn".to_string(),
            // #771: `alt+bsp` must not render as a bare `bsp` — the hint would then advertise a
            // chord it cannot tell apart from the plain delete.
            KeyCode::Backspace if self.alt => "alt+bsp".to_string(),
            KeyCode::Backspace => "bsp".to_string(),
            KeyCode::Delete => "del".to_string(),
            KeyCode::Enter => "enter".to_string(),
            KeyCode::Esc => "esc".to_string(),
            KeyCode::Char(c) => {
                let mut out = String::new();
                match (self.ctrl, self.alt) {
                    (true, true) => out.push_str("ctrl+alt+"),
                    (true, false) => out.push('^'),
                    (false, true) => out.push_str("alt+"),
                    (false, false) => {}
                }
                if self.ctrl {
                    out.push(c.to_ascii_uppercase());
                } else {
                    out.push(c);
                }
                out
            }
        }
    }

    /// The binding written the way [`Key::parse`] reads it — `ctrl+w`, `alt+backspace`, `shift+tab`.
    ///
    /// Unlike [`Key::label`], which is a compact HINT (`^W`) for the status row, this is the form
    /// an operator writes in `keybindings.composer`, so the self-map's rows can be pasted back.
    #[must_use]
    pub fn settings_text(self) -> String {
        let base = match self.code {
            KeyCode::Enter => "enter".to_string(),
            KeyCode::Esc => "esc".to_string(),
            KeyCode::Tab => "tab".to_string(),
            KeyCode::Up => "up".to_string(),
            KeyCode::Down => "down".to_string(),
            KeyCode::Left => "left".to_string(),
            KeyCode::Right => "right".to_string(),
            KeyCode::Home => "home".to_string(),
            KeyCode::End => "end".to_string(),
            KeyCode::PageUp => "pageup".to_string(),
            KeyCode::PageDown => "pagedown".to_string(),
            KeyCode::Backspace => "backspace".to_string(),
            KeyCode::Delete => "delete".to_string(),
            KeyCode::Char(c) => c.to_ascii_lowercase().to_string(),
        };
        let mut out = String::new();
        if self.ctrl {
            out.push_str("ctrl+");
        }
        if self.alt {
            out.push_str("alt+");
        }
        if self.shift {
            out.push_str("shift+");
        }
        out.push_str(&base);
        out
    }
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

impl DialogKey {
    /// Parse an action name as written in settings.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "confirm" => Some(Self::Confirm),
            "cancel" => Some(Self::Cancel),
            "amend" => Some(Self::Amend),
            "allow-always" | "allow_always" | "allow" => Some(Self::AllowAlways),
            "explain" => Some(Self::Explain),
            _ => None,
        }
    }
}

/// What a key means on the **composer**.
///
/// The exit/interrupt family is split by **policy**, not by key: rebinding moves the key and
/// leaves the condition attached to it (see the module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposerKey {
    /// `Enter` — submit the typed prompt.
    Submit,
    /// `Esc` — interrupt the running turn (§9.5) and, on an idle non-empty composer, the
    /// double-press clear (§3.5).
    Interrupt,
    /// `Ctrl-C` — interrupt, and **double-press to exit** on an idle composer (§9.5).
    InterruptExit,
    /// `Ctrl-D` — the exit intent, but **only on an empty composer** (§9.5).
    ExitIfEmpty,
    /// `Ctrl-Q` — the unconditional exit intent (§10).
    Exit,
    /// `shift+tab` — cycle the interactive permission mode (**T-40**).
    CycleMode,
    /// `Ctrl-O` — toggle the full-screen transcript scrollback view (**T-44**).
    ToggleTranscript,
    /// `Ctrl-F` — toggle the full-screen transcript whatever the mode. In quiet mode
    /// [`Self::ToggleTranscript`] expands a single row, so the whole view needs its own chord.
    FullTranscript,
    /// `Ctrl-R` — collapse/expand the rendered thinking block (**T-24**).
    ToggleThinking,
    /// `Ctrl-L` — a full redraw of the frame, plus a re-assert of raw mode (#745).
    ///
    /// The key every terminal operator reaches for when the screen is garbled. Jack had none:
    /// `tui.rs` cleared the terminal once at startup and never again, so a stray write (a child
    /// process that opened `/dev/tty`, a tool that echoed an escape sequence) survived until the
    /// next frame happened to overwrite those exact cells — and a notice painted over the
    /// composer row could never be cleared at all.
    ///
    /// The action does BOTH halves because a garbled screen is usually the symptom and not the
    /// disease: if the pane was knocked out of raw mode (#745), erasing it alone leaves the next
    /// keystroke still uninterpreted. So the reader erases the terminal and re-asserts raw mode
    /// in the same press.
    Redraw,
    /// `Ctrl-G` — expand the last finished tool card's output in the pager (#319).
    ToggleCardPager,
    /// `Ctrl-K` — stop the sub-agents deliberately left running in the background (#371).
    ///
    /// A background child is detached by design (cancelling the turn never kills it), so it needs
    /// its own stop. `Esc`/`Ctrl-C` remain the turn's interrupt; this is a separate intent.
    StopAgents,
    /// `Ctrl-P` — expand/collapse the running child agents' raw tool calls (#472).
    ///
    /// The agent tree is compact by default so a busy child cannot make it flap; this key is how
    /// the operator opts into the raw command lines.
    ToggleAgentDetail,
    /// `Shift+Down` — cycle to the next active agent's view (#387), wrapping through main.
    NextAgent,
    /// `Shift+Up` — cycle to the previous active agent's view (#387), wrapping through main.
    PrevAgent,
    /// `Ctrl-T` — open/close the **task list** (#295 gap 4).
    ///
    /// The model's own checklist arrived as a `TodoWrite` call and lived only as a plan row in the
    /// transcript — scrolled away, with no way to ask for the current state again. This is that
    /// view's key. (The onboarding screen's syntax-theme toggle is a different screen's binding;
    /// [`toggles_theme`] still owns it there.)
    ToggleTaskList,
    /// `Ctrl-B` — open/close the **background-task list** (#295 gap 2b).
    ///
    /// Gap 2 put a count of live detached children on the status row, but the operator could see
    /// the number and not what it counted. This is that list's key. `Ctrl-B` is unbound elsewhere
    /// in the composer (no other action claims it, and it is not on the `Ctrl-C`/`Ctrl-D` policy
    /// paths — those are `InterruptExit` and `ExitIfEmpty`), so it takes the chord from nothing.
    /// A multiplexer that claims it can be answered with a settings rebind; the hint follows the
    /// live binding (T-50) rather than naming a hard-coded key.
    ToggleBackgroundTasks,
    /// `Ctrl-X` — stop the row the **open background-task list** has selected (#617).
    ///
    /// `Ctrl-K` ([`ComposerKey::StopAgents`]) stops EVERY live child of the session, which is the
    /// wrong instrument once the panel exists: with three pollers armed and one wedged, the operator
    /// could see which row was dead and had no key that acted on that row alone. This is that key.
    /// It does nothing unless the panel is open with a row selected, so a composer press with
    /// nothing in the background keeps its old (no-op) meaning.
    ///
    /// `Ctrl-X` is free: no other composer action claims it, it is not on the `Ctrl-C`/`Ctrl-D`
    /// policy paths, and the reader's raw fall-through ignores an unbound ctrl letter.
    StopBackgroundRow,
    /// `Ctrl-U` — delete from the caret back to the start of its physical line (#530).
    ///
    /// Readline's line-discard, and §3.2's `cursor.deleteToLineStart()`. Distinct from the
    /// exit/interrupt family (which owns `Ctrl-C`/`Ctrl-D`) and from [`ComposerKey::StopAgents`]
    /// (`Ctrl-K`, the kill-to-line-END partner this table cannot also bind). The kill is confined to
    /// the caret's own line, so a multiline draft keeps its earlier lines.
    DeleteToLineStart,
    /// `Ctrl-W` / `alt+bsp` — delete from the caret back to the start of the previous word (#771).
    ///
    /// Readline's `unix-word-rubout`, the word-sized sibling of [`ComposerKey::DeleteToLineStart`].
    /// Line-confined like that kill: it stops at the caret's own line start rather than eating the
    /// `\n` and joining lines. `Ctrl-W` was free (the reader's raw fall-through ignores an unbound
    /// ctrl letter), and `alt+bsp` is its second binding for the terminals that send the Esc path.
    DeleteWordBack,
    /// `Tab` — complete the composer from the open dropdown (#289, T-48).
    ///
    /// Completion used to be a raw-key special case in the reader (`KeyCode::Tab` compared
    /// directly against the table's `Key::TAB`), which put it outside the T-49 override surface:
    /// the key could not be rebound, and the footer's `⇥ complete` was a hard-coded string rather
    /// than a derivation from the live table. As an action it behaves like every other one — one
    /// binding in the one table, parseable from settings, and the hint follows a rebind.
    ///
    /// `Tab` stays the default chord, so the observable behaviour is unchanged: an open dropdown
    /// is extended (`MenuKey::Complete`), and a closed dropdown on an empty composer still enters
    /// block-focus (#358).
    Complete,
    /// `←` — move the caret one position left (#289, T-48).
    MoveLeft,
    /// `→` — move the caret one position right (#289, T-48).
    MoveRight,
    /// `ctrl+←` — move the caret one WORD left (#289, T-48).
    WordLeft,
    /// `ctrl+→` — move the caret one WORD right (#289, T-48).
    WordRight,
    /// `Backspace` — delete the character before the caret (#289, T-48).
    DeleteBack,
    /// `Delete` — delete the character under the caret (#289, T-48).
    DeleteForward,
    /// `↑` — the previous input-history entry while editing, one line of scrollback while reading.
    ///
    /// The empty-composer split is the ACTION's policy, not the key's: rebinding moves which key
    /// fires it, never whether an empty composer scrolls instead of walking history (T-49).
    PrevEntryOrScrollUp,
    /// `↓` — the next input-history entry while editing, one line of scrollback while reading.
    NextEntryOrScrollDown,
    /// `Home` — the start of the caret's line while editing, the top of the transcript while empty.
    HomeOrScrollTop,
    /// `Ctrl-A` — the start of the caret's line, always, with no transcript meaning (#178, site 2).
    ///
    /// Distinct from [`ComposerKey::HomeOrScrollTop`] on purpose: `Home` on an empty composer is
    /// the transcript's top, which is useful and must not move, whereas `Ctrl-A` is the chord a
    /// herdr client presses to put the caret at the line start mid-entry — so it keeps its
    /// readline meaning whatever the composer holds, and an empty-composer press is a no-op
    /// rather than a scroll.
    LineStart,
    /// `End` — the end of the caret's line while editing, the tail of the transcript while empty.
    EndOrScrollTail,
    /// `ctrl+End` — the live tail from anywhere, even mid-edit (#343).
    ScrollTail,
    /// `PgUp` — a page of scrollback toward older content (#215).
    ScrollPageUp,
    /// `PgDn` — a page of scrollback toward newer content (#215).
    ScrollPageDown,
    /// Alt+Enter or Ctrl+J — insert a newline instead of submitting (#740).
    ///
    /// `shift+Enter` already did this, but only where the terminal honours the keyboard-enhancement
    /// protocol; the operator's report was that a multiline message was impossible in a common
    /// terminal. These two chords are distinguishable on the plain wire (ESC CR and LF), and the
    /// trailing-`\\` continuation stays as the third spelling.
    Newline,
    /// `Ctrl-V` — attach the clipboard's IMAGE to this prompt (#740).
    ///
    /// The operator pasted a screenshot and nothing was attached, because Jack could only WRITE the
    /// clipboard; there was no read path at all. A bracketed paste is text by definition, so an
    /// image needs its own intent. `Ctrl-V` is free in the composer (no other action claims it, and
    /// it is not on the `Ctrl-C`/`Ctrl-D` policy paths), and the reader treats it as a best-effort
    /// probe: on a text-only clipboard it says so and attaches nothing.
    PasteImage,
    /// `Ctrl-Shift-C` — copy the last answer's **SOURCE** to the clipboard via OSC 52 (#550).
    ///
    /// A mouse selection copies the RENDERED text: the gutter glyphs, the folded rows rejoined and
    /// the band padding are the screen's, not the model's. That is the wrong payload when the
    /// operator wants to paste the answer somewhere else as markdown, so this is its own intent —
    /// the raw source the model wrote, byte-for-byte, with no terminal chrome in it.
    CopySource,
    /// `Ctrl-Y` — accept the pending `!`-command **suggestion** (#547).
    ///
    /// The `!` review runs in the background and lands as a non-blocking suggestion row, so the
    /// operator needs a key that says "do that" WITHOUT typing it out. An action in the one table
    /// rather than a raw key, so the T-49 override surface covers it and the suggestion row names
    /// the LIVE chord (T-50).
    ///
    /// `Ctrl-Y` is free in the composer: no other action claims it, it is not on the
    /// `Ctrl-C`/`Ctrl-D` policy paths, and the reader's raw fall-through ignores an unbound ctrl
    /// letter — so binding it takes the chord from nothing.
    AcceptSuggestion,
}

impl ComposerKey {
    /// Parse an action name as written in settings.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "submit" => Some(Self::Submit),
            "interrupt" => Some(Self::Interrupt),
            "interrupt-exit" | "interrupt_exit" => Some(Self::InterruptExit),
            "exit-if-empty" | "exit_if_empty" => Some(Self::ExitIfEmpty),
            "exit" => Some(Self::Exit),
            "cycle-mode" | "cycle_mode" => Some(Self::CycleMode),
            "toggle-transcript" | "toggle_transcript" => Some(Self::ToggleTranscript),
            "full-transcript" | "full_transcript" => Some(Self::FullTranscript),
            "toggle-thinking" | "toggle_thinking" => Some(Self::ToggleThinking),
            // #745: the redraw action. Named here like every other one, so the T-49 override
            // surface covers it — an operator whose terminal already owns `ctrl+l` can rebind it.
            "redraw" => Some(Self::Redraw),
            "toggle-card-pager" | "toggle_card_pager" => Some(Self::ToggleCardPager),
            "stop-agents" | "stop_agents" => Some(Self::StopAgents),
            "toggle-agent-detail" | "toggle_agent_detail" => Some(Self::ToggleAgentDetail),
            "next-agent" | "next_agent" => Some(Self::NextAgent),
            "prev-agent" | "prev_agent" => Some(Self::PrevAgent),
            "toggle-task-list" | "toggle_task_list" => Some(Self::ToggleTaskList),
            "toggle-background-tasks" | "toggle_background_tasks" => {
                Some(Self::ToggleBackgroundTasks)
            }
            "stop-background-row" | "stop_background_row" => Some(Self::StopBackgroundRow),
            "delete-to-line-start" | "delete_to_line_start" => Some(Self::DeleteToLineStart),
            // #771: readline's `unix-word-rubout`, the word-sized sibling of the line kill above.
            "delete-word-back" | "delete_word_back" => Some(Self::DeleteWordBack),
            // #289 (T-48): the completion action, so `tab` is an override like any other chord.
            "complete" => Some(Self::Complete),
            // #289 (T-48): the caret and scrollback actions. These were the last raw-key paths in
            // the reader, so naming them here is what puts them under the T-49 override surface.
            "move-left" | "move_left" => Some(Self::MoveLeft),
            "move-right" | "move_right" => Some(Self::MoveRight),
            "word-left" | "word_left" => Some(Self::WordLeft),
            "word-right" | "word_right" => Some(Self::WordRight),
            "delete-back" | "delete_back" => Some(Self::DeleteBack),
            "delete-forward" | "delete_forward" => Some(Self::DeleteForward),
            "prev-entry-or-scroll-up" | "prev_entry_or_scroll_up" => {
                Some(Self::PrevEntryOrScrollUp)
            }
            "next-entry-or-scroll-down" | "next_entry_or_scroll_down" => {
                Some(Self::NextEntryOrScrollDown)
            }
            "home-or-scroll-top" | "home_or_scroll_top" => Some(Self::HomeOrScrollTop),
            "line-start" | "line_start" => Some(Self::LineStart),
            "end-or-scroll-tail" | "end_or_scroll_tail" => Some(Self::EndOrScrollTail),
            "scroll-tail" | "scroll_tail" => Some(Self::ScrollTail),
            "scroll-page-up" | "scroll_page_up" => Some(Self::ScrollPageUp),
            "scroll-page-down" | "scroll_page_down" => Some(Self::ScrollPageDown),
            "newline" => Some(Self::Newline),
            "paste-image" | "paste_image" => Some(Self::PasteImage),
            "copy-source" | "copy_source" => Some(Self::CopySource),
            "accept-suggestion" | "accept_suggestion" => Some(Self::AcceptSuggestion),
            _ => None,
        }
    }

    /// Every composer action, in table order — what the self-map iterates to list the live chords.
    ///
    /// [`tests::every_action_name_is_reachable_from_all`] reds if a name `parse` accepts is not
    /// listed here, so this cannot silently fall behind the enum.
    pub const ALL: &'static [Self] = &[
        Self::Submit,
        Self::Interrupt,
        Self::InterruptExit,
        Self::ExitIfEmpty,
        Self::Exit,
        Self::CycleMode,
        Self::ToggleTranscript,
        Self::FullTranscript,
        Self::ToggleThinking,
        Self::Redraw,
        Self::ToggleCardPager,
        Self::StopAgents,
        Self::ToggleAgentDetail,
        Self::NextAgent,
        Self::PrevAgent,
        Self::ToggleTaskList,
        Self::ToggleBackgroundTasks,
        Self::StopBackgroundRow,
        Self::DeleteToLineStart,
        Self::DeleteWordBack,
        Self::Complete,
        Self::MoveLeft,
        Self::MoveRight,
        Self::WordLeft,
        Self::WordRight,
        Self::DeleteBack,
        Self::DeleteForward,
        Self::PrevEntryOrScrollUp,
        Self::NextEntryOrScrollDown,
        Self::HomeOrScrollTop,
        Self::LineStart,
        Self::EndOrScrollTail,
        Self::ScrollTail,
        Self::ScrollPageUp,
        Self::ScrollPageDown,
        Self::Newline,
        Self::PasteImage,
        Self::CopySource,
        Self::AcceptSuggestion,
    ];

    /// The action's settings name — the spelling [`ComposerKey::parse`] accepts, so a map row can
    /// be pasted straight back into `keybindings.composer`.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Submit => "submit",
            Self::Interrupt => "interrupt",
            Self::InterruptExit => "interrupt-exit",
            Self::ExitIfEmpty => "exit-if-empty",
            Self::Exit => "exit",
            Self::CycleMode => "cycle-mode",
            Self::ToggleTranscript => "toggle-transcript",
            Self::FullTranscript => "full-transcript",
            Self::ToggleThinking => "toggle-thinking",
            Self::Redraw => "redraw",
            Self::ToggleCardPager => "toggle-card-pager",
            Self::StopAgents => "stop-agents",
            Self::ToggleAgentDetail => "toggle-agent-detail",
            Self::NextAgent => "next-agent",
            Self::PrevAgent => "prev-agent",
            Self::ToggleTaskList => "toggle-task-list",
            Self::ToggleBackgroundTasks => "toggle-background-tasks",
            Self::StopBackgroundRow => "stop-background-row",
            Self::DeleteToLineStart => "delete-to-line-start",
            Self::DeleteWordBack => "delete-word-back",
            Self::Complete => "complete",
            Self::MoveLeft => "move-left",
            Self::MoveRight => "move-right",
            Self::WordLeft => "word-left",
            Self::WordRight => "word-right",
            Self::DeleteBack => "delete-back",
            Self::DeleteForward => "delete-forward",
            Self::PrevEntryOrScrollUp => "prev-entry-or-scroll-up",
            Self::NextEntryOrScrollDown => "next-entry-or-scroll-down",
            Self::HomeOrScrollTop => "home-or-scroll-top",
            Self::LineStart => "line-start",
            Self::EndOrScrollTail => "end-or-scroll-tail",
            Self::ScrollTail => "scroll-tail",
            Self::ScrollPageUp => "scroll-page-up",
            Self::ScrollPageDown => "scroll-page-down",
            Self::Newline => "newline",
            Self::PasteImage => "paste-image",
            Self::CopySource => "copy-source",
            Self::AcceptSuggestion => "accept-suggestion",
        }
    }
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
    ///
    /// Spelled out, never the bare wire token (#295 U4): a footer reading just `default` told the
    /// user nothing. The words say what the engine does — `default` consults the ruleset,
    /// `bypass` allows everything.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Default => "default permissions",
            Self::BypassPermissions => "bypass permissions",
        }
    }
}

/// The resolved key → action table for **both** interactive contexts (T-48/T-49).
///
/// [`Keymap::defaults`] is the pinned table; a session merges user overrides over it and hands the
/// result to the key reader and the renderer, so both dispatch and footer hints read the same
/// bindings. One key maps to at most one action per context; one action may have several keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    /// Composer bindings, in table order (the order the hints read).
    composer: Vec<(Key, ComposerKey)>,
    /// Permission-dialog bindings.
    dialog: Vec<(Key, DialogKey)>,
    /// Pointer bindings (#289, T-48) — the mouse's own rows.
    ///
    /// The pointer is deliberately NOT a [`Key`]: a `Key` row would let a keyboard chord forge a
    /// click, and every `Key` carries modifiers that a terminal reports inconsistently across
    /// `crossterm` releases for a wheel event. A separate row type keeps the two seams honest.
    pointer: Vec<(PointerKind, PointerAction)>,
    /// #771: whether [`Keymap::context_hints`] is non-empty. Off on the default single-line
    /// footer, so a one-line session never renders a string it does not draw.
    context_hints: bool,
}

/// What a pointer event IS, independent of any button (#289, T-48).
///
/// Resolution matches on this alone, which is what makes one action reachable from any report
/// carrying the same kind: a remap cannot depend on which button a given terminal happens to
/// report for a wheel event, and a drag reported with a different button still drags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerKind {
    /// Wheel toward older content.
    ScrollUp,
    /// Wheel toward newer content.
    ScrollDown,
    /// A button went down.
    Press,
    /// The pointer moved with a button held.
    Drag,
    /// A button was released.
    Release,
}

/// The pointer action a [`PointerKind`] resolves to (#289, T-48).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerAction {
    /// Scroll the transcript toward older content.
    ScrollUp,
    /// Scroll the transcript toward the newest content.
    ScrollDown,
    /// The pointer went down — places the caret in the composer, starts a selection in the
    /// transcript (#343).
    Press,
    /// Extend the selection (#343).
    Drag,
    /// Release — copy the selection and clear it (#343, #363).
    Release,
}

impl PointerKind {
    /// Parse a pointer kind as written in settings (`scroll-up`, `press`, …).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "scroll-up" | "scroll_up" => Some(Self::ScrollUp),
            "scroll-down" | "scroll_down" => Some(Self::ScrollDown),
            "press" => Some(Self::Press),
            "drag" => Some(Self::Drag),
            "release" => Some(Self::Release),
            _ => None,
        }
    }
}

impl PointerAction {
    /// Parse a pointer action name as written in settings.
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "scroll-up" | "scroll_up" => Some(Self::ScrollUp),
            "scroll-down" | "scroll_down" => Some(Self::ScrollDown),
            "press" => Some(Self::Press),
            "drag" => Some(Self::Drag),
            "release" => Some(Self::Release),
            _ => None,
        }
    }
}

impl Default for Keymap {
    fn default() -> Self {
        Self::defaults()
    }
}

impl Keymap {
    /// The pinned bindings (spec §6 + `TUI_ARCHITECTURE_SPEC` §9.5/§10).
    #[must_use]
    pub fn defaults() -> Self {
        Self {
            composer: vec![
                (Key::ENTER, ComposerKey::Submit),
                (Key::ESC, ComposerKey::Interrupt),
                (Key::CTRL_C, ComposerKey::InterruptExit),
                (Key::CTRL_D, ComposerKey::ExitIfEmpty),
                (Key::CTRL_Q, ComposerKey::Exit),
                // #745: the conventional redraw chord. Free in this table (no other action claims
                // `ctrl+l`) and off the `Ctrl-C`/`Ctrl-D` policy paths, so it takes the chord from
                // nothing — and it gives the operator the one recovery key the screen was missing.
                (Key::CTRL_L, ComposerKey::Redraw),
                // #178 site 2: the chord a herdr-web client presses to reach the start of the
                // entry. It takes the chord from nothing — no composer action claims `ctrl+a` —
                // and it is not on the `Ctrl-C`/`Ctrl-D` policy paths.
                (Key::CTRL_A, ComposerKey::LineStart),
                (Key::SHIFT_TAB, ComposerKey::CycleMode),
                (Key::CTRL_O, ComposerKey::ToggleTranscript),
                (Key::CTRL_F, ComposerKey::FullTranscript),
                (Key::CTRL_R, ComposerKey::ToggleThinking),
                (Key::CTRL_G, ComposerKey::ToggleCardPager),
                (Key::CTRL_K, ComposerKey::StopAgents),
                (Key::CTRL_P, ComposerKey::ToggleAgentDetail),
                (Key::SHIFT_DOWN, ComposerKey::NextAgent),
                (Key::SHIFT_UP, ComposerKey::PrevAgent),
                (Key::CTRL_T, ComposerKey::ToggleTaskList),
                // #295 gap 2b: the live background-task list. One binding in the one table, so the
                // footer hint is derived from it (T-50) rather than hard-coded.
                (Key::CTRL_B, ComposerKey::ToggleBackgroundTasks),
                // #617: the panel's stop key. One binding in the one table, so the panel's footer
                // hint derives from it (T-50) rather than naming a hard-coded chord.
                (Key::CTRL_X, ComposerKey::StopBackgroundRow),
                // #530: readline's Ctrl-U — kill from the caret back to the start of its line.
                // The partner kill (`Ctrl-K`, kill-to-line-END) cannot live here: that chord stops
                // the background sub-agents (#371), so only the line-start half is bound.
                (Key::CTRL_U, ComposerKey::DeleteToLineStart),
                // #771: readline's `unix-word-rubout`. Two bindings, one action in the same table
                // (as `ctrl+down`/`ctrl+up` do for the agent cycle): `ctrl+w` is the readline
                // chord, `alt+bsp` the one a terminal sends for it on the Esc path.
                (Key::CTRL_W, ComposerKey::DeleteWordBack),
                (Key::ALT_BACKSPACE, ComposerKey::DeleteWordBack),
                // #289 (T-48): plain `Tab` completes the composer from the open dropdown. It was
                // a raw-key path in the reader, outside this table — so it could not be rebound
                // and the footer hard-coded its glyph. Default chord unchanged: this row is what
                // makes the T-49 override surface cover it.
                (Key::TAB, ComposerKey::Complete),
                // #740: the multiline keys that survive a terminal without CSI-u. Two bindings,
                // one action: `alt+enter` (ESC CR) and `ctrl+j` (a bare LF, which raw mode reports
                // as a ctrl-modified char rather than as Enter).
                (Key::ALT_ENTER, ComposerKey::Newline),
                (Key::CTRL_J, ComposerKey::Newline),
                // #740: attach the clipboard's image. A bracketed paste is TEXT by definition, so
                // an image needs an intent of its own; `ctrl+v` is free in the composer.
                (Key::CTRL_V, ComposerKey::PasteImage),
                // #547: accept the pending `!`-command suggestion. A row in this table rather
                // than a raw key, so the T-49 override surface covers it and the suggestion row
                // names the LIVE chord (T-50) instead of a hard-coded glyph.
                (Key::CTRL_Y, ComposerKey::AcceptSuggestion),
                // #550: copy the last answer's SOURCE. Shifted on purpose: a legacy terminal
                // reports `ctrl+shift+c` as a bare 0x03, so the binding simply never matches there
                // and `Ctrl-C` keeps its interrupt meaning rather than being stolen by a copy key.
                (Key::CTRL_SHIFT_C, ComposerKey::CopySource),
                // #387 live shape: the same two actions reachable on an alternate chord. These
                // are second bindings in the SAME table (not a new action or table); `shift+↓`
                // stays primary so the header hint and override docs do not change order.
                (Key::CTRL_DOWN, ComposerKey::NextAgent),
                (Key::CTRL_UP, ComposerKey::PrevAgent),
                // #289 (T-48): the edit/scroll cursors. These were raw `KeyCode` comparisons in
                // the reader, so a settings override could not reach them and the caret story sat
                // outside the one table. Each row is an ACTION, not a key: the empty-composer
                // scroll/history split lives in the arm, so a rebind moves the key and never the
                // policy (T-49). Default chords are unchanged — this is the same behaviour, routed
                // through the table.
                (Key::LEFT, ComposerKey::MoveLeft),
                (Key::RIGHT, ComposerKey::MoveRight),
                (Key::CTRL_LEFT, ComposerKey::WordLeft),
                (Key::CTRL_RIGHT, ComposerKey::WordRight),
                (Key::BACKSPACE, ComposerKey::DeleteBack),
                (Key::DELETE, ComposerKey::DeleteForward),
                (Key::UP, ComposerKey::PrevEntryOrScrollUp),
                (Key::DOWN, ComposerKey::NextEntryOrScrollDown),
                (Key::HOME, ComposerKey::HomeOrScrollTop),
                (Key::END, ComposerKey::EndOrScrollTail),
                (Key::CTRL_END, ComposerKey::ScrollTail),
                (Key::PAGE_UP, ComposerKey::ScrollPageUp),
                (Key::PAGE_DOWN, ComposerKey::ScrollPageDown),
            ],
            dialog: vec![
                (Key::ENTER, DialogKey::Confirm),
                (Key::ESC, DialogKey::Cancel),
                (Key::TAB, DialogKey::Amend),
                (Key::SHIFT_TAB, DialogKey::AllowAlways),
                (Key::CTRL_E, DialogKey::Explain),
                // T-38: while a dialog is OPEN, `Ctrl-C` answers **no** rather than killing the
                // app — the same intent as `Esc` (deny/cancel), so the one keymap owns both.
                (Key::CTRL_C, DialogKey::Cancel),
            ],
            // #289 (T-48): the pointer's rows. Today's exact matrix — the wheel scrolls, and a
            // left press/drag/release is Jack's own selection (#343, #363). Resolution is by
            // `PointerKind` alone (below), so these rows are reachable from any report carrying
            // that kind, which is what makes the seam honest across terminals.
            pointer: vec![
                (PointerKind::ScrollUp, PointerAction::ScrollUp),
                (PointerKind::ScrollDown, PointerAction::ScrollDown),
                (PointerKind::Press, PointerAction::Press),
                (PointerKind::Drag, PointerAction::Drag),
                (PointerKind::Release, PointerAction::Release),
            ],
            context_hints: false,
        }
    }

    /// The composer action bound to `key`, if any.
    #[must_use]
    pub fn composer(&self, key: Key) -> Option<ComposerKey> {
        self.composer
            .iter()
            .find(|(bound, _)| *bound == key)
            .map(|(_, action)| *action)
    }

    /// The key bound to a composer `action`, if any — so a hint can name the **live** binding
    /// instead of a hard-coded default (the T-50 rule; used by the collapsed tool-block hint, #336).
    #[must_use]
    pub fn composer_binding(&self, action: ComposerKey) -> Option<Key> {
        self.composer
            .iter()
            .find(|(_, bound)| *bound == action)
            .map(|(key, _)| *key)
    }

    /// Every key bound to a composer `action`, in table order — the first is the primary that a
    /// hint advertises, the rest are alternates (#387: one action, two chords, so a terminal that
    /// drops `shift` from an arrow still reaches the view).
    #[must_use]
    pub fn composer_bindings(&self, action: ComposerKey) -> Vec<Key> {
        self.composer
            .iter()
            .filter(|(_, bound)| *bound == action)
            .map(|(key, _)| *key)
            .collect()
    }

    /// The dialog action bound to `key`, if any.
    #[must_use]
    pub fn dialog(&self, key: Key) -> Option<DialogKey> {
        self.dialog
            .iter()
            .find(|(bound, _)| *bound == key)
            .map(|(_, action)| *action)
    }

    /// The pointer action bound to a `kind`, if any (#289, T-48).
    ///
    /// Matches on the **kind** alone — never on a button or a modifier. A wheel arrives as
    /// `ScrollUp`/`ScrollDown` on every terminal, but the button a `crossterm` release reports for
    /// a drag is not uniform across versions and multiplexers; keying on the kind is what makes the
    /// same action reachable from whichever report produced it (acceptance 2), and it keeps a
    /// remap from depending on a terminal's button encoding.
    #[must_use]
    pub fn pointer(&self, kind: PointerKind) -> Option<PointerAction> {
        self.pointer
            .iter()
            .find(|(bound, _)| *bound == kind)
            .map(|(_, action)| *action)
    }

    /// The pointer kind bound to an `action`, if any — so a hint or a remap can name the live row.
    #[must_use]
    pub fn pointer_binding(&self, action: PointerAction) -> Option<PointerKind> {
        self.pointer
            .iter()
            .find(|(_, bound)| *bound == action)
            .map(|(kind, _)| *kind)
    }

    /// Bind a pointer `kind` to an action, with the same one-to-one rule the keys use.
    pub fn bind_pointer(&mut self, action: PointerAction, kind: PointerKind) {
        self.pointer
            .retain(|(bound, existing)| *bound != kind && *existing != action);
        self.pointer.push((kind, action));
    }

    /// Remove every pointer kind bound to an action (the `null` override).
    pub fn unbind_pointer(&mut self, action: PointerAction) {
        self.pointer.retain(|(_, existing)| *existing != action);
    }

    /// Apply one `pointer.<action> = "<kind>"` override, the pointer's form of
    /// [`Self::apply_composer_override`].
    pub fn apply_pointer_override(
        &mut self,
        action: &str,
        kind: Option<&str>,
    ) -> Result<(), String> {
        let action = PointerAction::parse(action)
            .ok_or_else(|| format!("unknown pointer action `{action}`"))?;
        match kind {
            Some(text) => {
                let kind = PointerKind::parse(text).ok_or_else(|| {
                    format!("unknown pointer kind `{text}` for pointer action `{action:?}`")
                })?;
                self.bind_pointer(action, kind);
            }
            None => self.unbind_pointer(action),
        }
        Ok(())
    }

    /// Bind `key` to a composer action, replacing both the key's previous action and the action's
    /// previous key (one action per key; one key per action).
    pub fn bind_composer(&mut self, action: ComposerKey, key: Key) {
        self.composer
            .retain(|(bound, existing)| *bound != key && *existing != action);
        self.composer.push((key, action));
    }

    /// Remove every key bound to a composer action.
    pub fn unbind_composer(&mut self, action: ComposerKey) {
        self.composer.retain(|(_, existing)| *existing != action);
    }

    /// Bind `key` to a dialog action, with the same one-to-one rule.
    pub fn bind_dialog(&mut self, action: DialogKey, key: Key) {
        self.dialog
            .retain(|(bound, existing)| *bound != key && *existing != action);
        self.dialog.push((key, action));
    }

    /// Remove every key bound to a dialog action.
    pub fn unbind_dialog(&mut self, action: DialogKey) {
        self.dialog.retain(|(_, existing)| *existing != action);
    }

    /// Apply one `composer.<action> = "<key>"` override. A `None` binding (JSON `null`) removes
    /// every key for that action. Errors name the offending action or key; the caller reports them
    /// and keeps the defaults (fail-open).
    pub fn apply_composer_override(
        &mut self,
        action: &str,
        key: Option<&str>,
    ) -> Result<(), String> {
        let action = ComposerKey::parse(action)
            .ok_or_else(|| format!("unknown composer action `{action}`"))?;
        match key {
            Some(text) => {
                let key = Key::parse(text).ok_or_else(|| {
                    format!("unknown key `{text}` for composer action `{action:?}`")
                })?;
                self.bind_composer(action, key);
            }
            None => self.unbind_composer(action),
        }
        Ok(())
    }

    /// Apply one `dialog.<action> = "<key>"` override (same semantics as the composer form).
    pub fn apply_dialog_override(&mut self, action: &str, key: Option<&str>) -> Result<(), String> {
        let action =
            DialogKey::parse(action).ok_or_else(|| format!("unknown dialog action `{action}`"))?;
        match key {
            Some(text) => {
                let key = Key::parse(text).ok_or_else(|| {
                    format!("unknown key `{text}` for dialog action `{action:?}`")
                })?;
                self.bind_dialog(action, key);
            }
            None => self.unbind_dialog(action),
        }
        Ok(())
    }

    /// The idle status-row hint line, derived from the **live** bindings (T-50).
    ///
    /// The first two hints name composer _keys_ outside this table (scrolling and the slash menu
    /// are raw-key paths); completion, the mode-cycle, cancel and exit hints are read from the
    /// table so a rebound key is advertised under its new name and an unbound action disappears.
    /// Completion joined them in #289 (T-48): it was the last raw-key path whose hint was a
    /// hard-coded glyph, so a rebound `complete` used to be advertised as `⇥` regardless.
    /// The mode-cycle hint is what makes the composer's right-aligned mode chip actionable (#295
    /// U4). `ctrl+t` is NOT named here: it opens the task list (#295 gap 4) and only when there is
    /// one, so the renderer appends that hint itself — a key named here would advertise a panel a
    /// session with no `TodoWrite` cannot open (the dead-key class #145/T-50 bans).
    #[must_use]
    pub fn composer_hints(&self) -> String {
        let mut parts: Vec<String> =
            vec!["\u{2191}\u{2193} scroll".to_string(), "/ cmds".to_string()];
        // #289 (T-48): completion is an action now, so its hint follows the live binding. The
        // default `Tab` labels as `⇥`, so the rendered line is unchanged for everyone who never
        // touches settings; a rebind moves the glyph, and an unbound action drops the hint.
        if let Some((key, _)) = self
            .composer
            .iter()
            .find(|(_, action)| *action == ComposerKey::Complete)
        {
            parts.push(format!("{} complete", key.label()));
        }
        // #740: a multiline draft was impossible where the terminal drops CSI-u, so the newline
        // chords are advertised rather than discovered. The `shift+enter` half has no table row
        // (it is the Submit arm's modifier branch), so its glyph is literal; the alt half is
        // derived from the live binding like every other hint (T-50), so a rebind moves it.
        if let Some((key, _)) = self
            .composer
            .iter()
            .find(|(_, action)| *action == ComposerKey::Newline)
        {
            parts.push(format!("\u{21e7}\u{23ce}/{} newline", key.label()));
        }
        // #358: the expand key is advertised ONCE here, not on every collapsed transcript row.
        // Read from the live table like the rest (T-50), so a rebound key is never mis-advertised.
        if let Some((key, _)) = self
            .composer
            .iter()
            .find(|(_, action)| *action == ComposerKey::ToggleTranscript)
        {
            parts.push(format!("{} expand", key.label()));
        }
        if let Some((key, _)) = self
            .composer
            .iter()
            .find(|(_, action)| *action == ComposerKey::CycleMode)
        {
            parts.push(format!("{} mode", key.label()));
        }
        if let Some((key, _)) = self
            .composer
            .iter()
            .find(|(_, action)| *action == ComposerKey::InterruptExit)
        {
            parts.push(format!("{} cancel", key.label()));
        }
        if let Some((key, _)) = self
            .composer
            .iter()
            .find(|(_, action)| *action == ComposerKey::ExitIfEmpty)
            .or_else(|| {
                self.composer
                    .iter()
                    .find(|(_, action)| *action == ComposerKey::Exit)
            })
        {
            parts.push(format!("{} exit", key.label()));
        }
        parts.join(" \u{b7} ")
    }

    /// The busy status-row hint: the key bound to [`ComposerKey::Interrupt`], e.g.
    /// `esc to interrupt` (#295 U4).
    ///
    /// Derived from the **live** table like [`Self::composer_hints`] (T-50), so a rebound
    /// interrupt key is advertised under its new name; `None` when no key is bound.
    #[must_use]
    pub fn interrupt_hint(&self) -> Option<String> {
        self.composer
            .iter()
            .find(|(_, action)| *action == ComposerKey::Interrupt)
            .map(|(key, _)| format!("{} to interrupt", key.label()))
    }

    /// The **context** hint line — the second status line of `ui.status_lines=2` (#771).
    ///
    /// Deliberate counterpart to [`Self::composer_hints`]. That method is the fixed-form line the
    /// single-line footer draws and must stay byte-identical for every existing frame, so its
    /// wording (abbreviated nouns, `⇥/⌥↵ newline`, …) is frozen. This one is the roomier surface
    /// the opt-in second line buys: the operator who asked for two lines is the one who can afford
    /// to be told what `shift+down` actually does, so the nouns are spelled out.
    ///
    /// Derived **entirely from the live table** (T-50): every entry reads its own chord through
    /// [`Self::composer_binding`], so a rebind advertises the new key and an unbound action drops
    /// out — the dead-key ban (#145) holds by construction. Ordering follows likely need:
    /// navigation to a live view, then the views a session may earn, then the turn's own controls,
    /// then the incidental ones.
    ///
    /// Empty unless [`Self::set_context_hints`] was called, so a single-line session never renders
    /// a string it does not draw.
    #[must_use]
    pub fn context_hints(&self) -> String {
        if !self.context_hints {
            return String::new();
        }
        // (action, label). `Submit` is absent (Enter is discoverable on the composer) and
        // `ToggleAgentDetail` too (`ctrl+p` is a second view of something already labelled).
        const HINTS: &[(ComposerKey, &str)] = &[
            (ComposerKey::NextAgent, "watch agent"),
            (ComposerKey::ToggleTaskList, "tasks"),
            (ComposerKey::ToggleBackgroundTasks, "bg"),
            (ComposerKey::ToggleTranscript, "transcript"),
            (ComposerKey::ToggleThinking, "thinking"),
            (ComposerKey::CycleMode, "mode"),
            (ComposerKey::Complete, "complete"),
            (ComposerKey::Interrupt, "interrupt"),
            (ComposerKey::InterruptExit, "cancel"),
            (ComposerKey::ExitIfEmpty, "exit"),
            (ComposerKey::StopAgents, "stop agents"),
            (ComposerKey::PasteImage, "paste image"),
            (ComposerKey::Redraw, "redraw"),
        ];
        let mut parts: Vec<String> = Vec::with_capacity(HINTS.len());
        for (action, label) in HINTS {
            if let Some(key) = self.composer_binding(*action) {
                parts.push(format!("{} {label}", key.label()));
            }
        }
        parts.join(" \u{b7} ")
    }

    /// Opt into the context view (`ui.status_lines=2`, #771). Set once at launch; the footer reads
    /// [`Self::context_hints`] only on the two-line path, so this switch never changes a one-line
    /// frame.
    pub fn set_context_hints(&mut self, on: bool) {
        self.context_hints = on;
    }
}

/// Map a key to its **default** permission-dialog intent (spec §6), or `None` if the key is not a
/// dialog binding. A live session uses its merged [`Keymap`]; this is the pinned default table.
#[must_use]
pub fn dialog_key(key: Key) -> Option<DialogKey> {
    Keymap::defaults().dialog(key)
}

/// Map a key to its **default** composer intent, or `None` if it is not a composer binding.
///
/// The **double-press** timing around `Ctrl-C` and the "empty composer" condition on `Ctrl-D` are
/// policy applied by the UI loop — this map is pure. A live session uses its merged [`Keymap`].
#[must_use]
pub fn composer_key(key: Key) -> Option<ComposerKey> {
    Keymap::defaults().composer(key)
}

/// The default idle status-row hint line (the pinned table's [`Keymap::composer_hints`]).
#[must_use]
pub fn composer_hints() -> String {
    Keymap::defaults().composer_hints()
}

/// The onboarding syntax-theme toggle (§2): `ctrl+t`. Returns `true` for that key.
#[must_use]
pub fn toggles_theme(key: Key) -> bool {
    key == Key::CTRL_T
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dialog_keys_match_spec_section_6() {
        assert_eq!(dialog_key(Key::ENTER), Some(DialogKey::Confirm));
        assert_eq!(dialog_key(Key::ESC), Some(DialogKey::Cancel));
        assert_eq!(dialog_key(Key::TAB), Some(DialogKey::Amend));
        assert_eq!(dialog_key(Key::SHIFT_TAB), Some(DialogKey::AllowAlways));
        assert_eq!(dialog_key(Key::CTRL_E), Some(DialogKey::Explain));
    }

    #[test]
    fn composer_enter_submits() {
        assert_eq!(composer_key(Key::ENTER), Some(ComposerKey::Submit));
    }

    /// T-40: `shift+tab` cycles the permission mode on the composer. Plain `Tab` is the dropdown's
    /// completion — an ACTION since #289 (T-48), no longer a raw-key path — so it maps to
    /// [`ComposerKey::Complete`] rather than being unbound.
    #[test]
    fn shift_tab_cycles_the_permission_mode() {
        assert_eq!(composer_key(Key::SHIFT_TAB), Some(ComposerKey::CycleMode));
        assert_eq!(composer_key(Key::TAB), Some(ComposerKey::Complete));
    }

    /// #387: `shift+↓` / `shift+↑` cycle the agent views on the composer, are parseable as user
    /// overrides, and are never dialog bindings. `Esc` keeps its table meaning — the key reader
    /// routes it to main BEFORE the interrupt when a view is open.
    #[test]
    fn shift_arrows_cycle_agent_views() {
        assert_eq!(composer_key(Key::SHIFT_DOWN), Some(ComposerKey::NextAgent));
        assert_eq!(composer_key(Key::SHIFT_UP), Some(ComposerKey::PrevAgent));
        assert_eq!(
            ComposerKey::parse("next-agent"),
            Some(ComposerKey::NextAgent)
        );
        assert_eq!(
            ComposerKey::parse("prev-agent"),
            Some(ComposerKey::PrevAgent)
        );
        assert_eq!(Key::parse("shift+down"), Some(Key::SHIFT_DOWN));
        assert_eq!(Key::parse("shift+up"), Some(Key::SHIFT_UP));
        assert_eq!(Key::SHIFT_DOWN.label(), "shift+\u{2193}");
        assert_eq!(dialog_key(Key::SHIFT_DOWN), None);
        assert_eq!(composer_key(Key::ESC), Some(ComposerKey::Interrupt));
        // #387 live shape: the alternate chords are second bindings on the same two actions —
        // parseable as overrides, labelled distinctly, and primary stays first for the hint.
        assert_eq!(composer_key(Key::CTRL_DOWN), Some(ComposerKey::NextAgent));
        assert_eq!(composer_key(Key::CTRL_UP), Some(ComposerKey::PrevAgent));
        assert_eq!(Key::parse("ctrl+down"), Some(Key::CTRL_DOWN));
        assert_eq!(Key::parse("ctrl+up"), Some(Key::CTRL_UP));
        assert_eq!(Key::CTRL_DOWN.label(), "ctrl+\u{2193}");
        assert_eq!(Key::CTRL_UP.label(), "ctrl+\u{2191}");
        let km = Keymap::defaults();
        assert_eq!(
            km.composer_bindings(ComposerKey::NextAgent),
            vec![Key::SHIFT_DOWN, Key::CTRL_DOWN]
        );
        assert_eq!(
            km.composer_bindings(ComposerKey::PrevAgent),
            vec![Key::SHIFT_UP, Key::CTRL_UP]
        );
        // A user override REPLACES the whole action, alternates included (one key per action).
        let mut overridden = Keymap::defaults();
        overridden.bind_composer(ComposerKey::NextAgent, Key::CTRL_T);
        assert_eq!(
            overridden.composer_bindings(ComposerKey::NextAgent),
            vec![Key::CTRL_T]
        );
    }

    /// T-40: the cycle moves between exactly the two modes that have a real engine meaning, and
    /// `from_bypass` round-trips so the indicator is derived from the engine's own flag.
    #[test]
    fn perm_mode_cycles_between_the_two_wired_modes() {
        assert_eq!(PermMode::Default.cycle(), PermMode::BypassPermissions);
        assert_eq!(PermMode::BypassPermissions.cycle(), PermMode::Default);
        assert_eq!(PermMode::Default.label(), "default permissions");
        assert_eq!(PermMode::BypassPermissions.label(), "bypass permissions");
        assert!(!PermMode::Default.bypass());
        assert!(PermMode::BypassPermissions.bypass());
        assert_eq!(PermMode::from_bypass(true), PermMode::BypassPermissions);
        assert_eq!(PermMode::from_bypass(false), PermMode::Default);
    }

    #[test]
    fn ctrl_t_toggles_the_theme() {
        assert!(toggles_theme(Key::CTRL_T));
        assert!(!toggles_theme(Key::ENTER));
    }

    /// #295 gap 2b: `ctrl+b` opens the live background-task list. The chord must be FREE — bound
    /// to exactly this one action — and it must not sit on the `Ctrl-C`/`Ctrl-D` policy paths,
    /// whose timing and empty-composer conditions belong to the exit/interrupt family.
    #[test]
    fn ctrl_b_opens_the_background_task_list() {
        assert_eq!(
            composer_key(Key::CTRL_B),
            Some(ComposerKey::ToggleBackgroundTasks)
        );
        assert_eq!(dialog_key(Key::CTRL_B), None, "a dialog never sees it");
        // The policy paths keep their own actions: binding this one moved nothing.
        assert_eq!(composer_key(Key::CTRL_C), Some(ComposerKey::InterruptExit));
        assert_eq!(composer_key(Key::CTRL_D), Some(ComposerKey::ExitIfEmpty));
        // Exactly one action owns the chord, and the action owns exactly one key.
        let km = Keymap::defaults();
        assert_eq!(
            km.composer_bindings(ComposerKey::ToggleBackgroundTasks),
            vec![Key::CTRL_B],
            "one binding in the one table, so the footer hint derives from it (T-50)"
        );
        // Parsable as a settings override, under the action name the docs use.
        assert_eq!(
            ComposerKey::parse("toggle-background-tasks"),
            Some(ComposerKey::ToggleBackgroundTasks)
        );
        assert_eq!(Key::parse("ctrl+b"), Some(Key::CTRL_B));
        assert_eq!(Key::CTRL_B.label(), "^B");
    }

    /// T-44: `ctrl+o` is the full-screen transcript-scrollback toggle on the composer, and — like
    /// the other composer/global keys — it is **not** a dialog binding (a dialog owns the keyboard
    /// while it is open).
    #[test]
    fn ctrl_o_toggles_the_transcript_screen() {
        assert_eq!(
            composer_key(Key::CTRL_O),
            Some(ComposerKey::ToggleTranscript)
        );
        assert_eq!(dialog_key(Key::CTRL_O), None);
    }

    /// #371: `ctrl+k` stops the sub-agents left running in the background. It is a composer
    /// binding only — the interrupt/exit family is untouched, and a dialog never sees it (the
    /// context map has no entry, so a resolution can never be routed to the stop action).
    #[test]
    fn ctrl_k_stops_background_agents() {
        assert_eq!(composer_key(Key::CTRL_K), Some(ComposerKey::StopAgents));
        assert_eq!(dialog_key(Key::CTRL_K), None);
        assert_eq!(
            ComposerKey::parse("stop-agents"),
            Some(ComposerKey::StopAgents)
        );
        assert_eq!(Key::parse("ctrl+k"), Some(Key::CTRL_K));
        // The stop action does not quietly take over the turn's interrupt keys.
        assert_eq!(composer_key(Key::ESC), Some(ComposerKey::Interrupt));
        assert_eq!(composer_key(Key::CTRL_C), Some(ComposerKey::InterruptExit));
    }

    /// #530: `ctrl+u` is readline's line-discard — it kills from the caret back to the start of its
    /// line. It is a composer binding only, parseable as a settings override, and it leaves the
    /// exit/interrupt family and the `Ctrl-K` stop-agents binding untouched.
    #[test]
    fn ctrl_u_deletes_to_the_line_start() {
        assert_eq!(
            composer_key(Key::CTRL_U),
            Some(ComposerKey::DeleteToLineStart)
        );
        assert_eq!(dialog_key(Key::CTRL_U), None, "a dialog never sees it");
        // The policy paths keep their own actions: binding this one moved nothing.
        assert_eq!(composer_key(Key::CTRL_C), Some(ComposerKey::InterruptExit));
        assert_eq!(composer_key(Key::CTRL_D), Some(ComposerKey::ExitIfEmpty));
        // The readline partner chord is TAKEN: `Ctrl-K` stops the background agents (#371), so the
        // kill-to-line-END half is deliberately not bound.
        assert_eq!(composer_key(Key::CTRL_K), Some(ComposerKey::StopAgents));
        // Exactly one action owns the chord, and the action owns exactly one key.
        let km = Keymap::defaults();
        assert_eq!(
            km.composer_bindings(ComposerKey::DeleteToLineStart),
            vec![Key::CTRL_U]
        );
        assert_eq!(
            ComposerKey::parse("delete-to-line-start"),
            Some(ComposerKey::DeleteToLineStart)
        );
        assert_eq!(Key::parse("ctrl+u"), Some(Key::CTRL_U));
        assert_eq!(Key::CTRL_U.label(), "^U");
    }

    /// #771: `ctrl+w` and `alt+bsp` are readline's `unix-word-rubout`. Composer-only, parseable as
    /// a settings override, and the chord pair must stay free of the interrupt/exit family and of
    /// the `Ctrl-U` line kill beside it.
    #[test]
    fn ctrl_w_deletes_the_word_back() {
        assert_eq!(composer_key(Key::CTRL_W), Some(ComposerKey::DeleteWordBack));
        assert_eq!(dialog_key(Key::CTRL_W), None, "a dialog never sees it");
        // Both default chords resolve to the one action, in table order.
        let km = Keymap::defaults();
        assert_eq!(
            km.composer_bindings(ComposerKey::DeleteWordBack),
            vec![Key::CTRL_W, Key::ALT_BACKSPACE]
        );
        // The neighbours keep their own actions: the kill is a WORD kill, not the line kill.
        assert_eq!(
            composer_key(Key::CTRL_U),
            Some(ComposerKey::DeleteToLineStart)
        );
        assert_eq!(composer_key(Key::CTRL_C), Some(ComposerKey::InterruptExit));
        assert_eq!(composer_key(Key::CTRL_D), Some(ComposerKey::ExitIfEmpty));
        assert_eq!(composer_key(Key::CTRL_K), Some(ComposerKey::StopAgents));
        // Plain Backspace is still the single-char delete, and never the word kill.
        assert_eq!(composer_key(Key::BACKSPACE), Some(ComposerKey::DeleteBack));
    }

    /// #771: the two chords parse from settings and label distinctly — an `alt+bsp` rendered as a
    /// bare `bsp` would advertise a chord the hint cannot tell apart from the plain delete.
    #[test]
    fn the_word_kill_chords_parse_and_label() {
        assert_eq!(
            ComposerKey::parse("delete-word-back"),
            Some(ComposerKey::DeleteWordBack)
        );
        assert_eq!(Key::parse("ctrl+w"), Some(Key::CTRL_W));
        assert_eq!(Key::parse("alt+bsp"), Some(Key::ALT_BACKSPACE));
        assert_eq!(Key::CTRL_W.label(), "^W");
        assert_eq!(Key::ALT_BACKSPACE.label(), "alt+bsp");
        assert_eq!(
            Key::BACKSPACE.label(),
            "bsp",
            "plain delete keeps its label"
        );
    }

    /// #178 site 2: `ctrl+a` is readline's `beginning-of-line` — the chord a herdr-web client
    /// presses to open the entry. Before this it was unbound, and an unbound ctrl character is
    /// SWALLOWED by the reader's raw fall-through, so the keystroke did nothing at all.
    ///
    /// The chord must be free (no composer action claimed it), must not sit on the
    /// `Ctrl-C`/`Ctrl-D` policy paths, and must be a composer action only — never a dialog one,
    /// since a dialog owns the keyboard while open.
    #[test]
    fn ctrl_a_moves_to_the_line_start() {
        assert_eq!(composer_key(Key::CTRL_A), Some(ComposerKey::LineStart));
        assert_eq!(dialog_key(Key::CTRL_A), None, "a dialog never sees it");
        // The policy paths keep their own actions: binding this one moved nothing.
        assert_eq!(composer_key(Key::CTRL_C), Some(ComposerKey::InterruptExit));
        assert_eq!(composer_key(Key::CTRL_D), Some(ComposerKey::ExitIfEmpty));
        // `Home` keeps its own dual action — `ctrl+a` must not have taken it.
        assert_eq!(composer_key(Key::HOME), Some(ComposerKey::HomeOrScrollTop));
        assert_eq!(
            composer_key(Key::CTRL_U),
            Some(ComposerKey::DeleteToLineStart),
            "the movement partner stays put"
        );
        // Exactly one action owns the chord, and the action owns exactly one key.
        let km = Keymap::defaults();
        assert_eq!(
            km.composer_bindings(ComposerKey::LineStart),
            vec![Key::CTRL_A]
        );
        // Parsable as a settings override, under the action name the docs use.
        assert_eq!(
            ComposerKey::parse("line-start"),
            Some(ComposerKey::LineStart)
        );
        assert_eq!(
            ComposerKey::parse("line_start"),
            Some(ComposerKey::LineStart)
        );
        assert_eq!(Key::parse("ctrl+a"), Some(Key::CTRL_A));
        assert_eq!(Key::CTRL_A.label(), "^A");
    }

    /// T-24: `ctrl+r` collapses/expands the rendered thinking block on the composer, and nothing
    /// else claims it (a dialog owns the keyboard while open, so it is not a dialog binding).
    #[test]
    fn ctrl_r_toggles_the_thinking_block() {
        assert_eq!(composer_key(Key::CTRL_R), Some(ComposerKey::ToggleThinking));
        assert_eq!(dialog_key(Key::CTRL_R), None);
        assert_eq!(
            ComposerKey::parse("toggle-thinking"),
            Some(ComposerKey::ToggleThinking)
        );
        assert_eq!(Key::parse("ctrl+r"), Some(Key::CTRL_R));
    }

    /// The interrupt/exit bindings are **operator-specified** (`TUI_ARCHITECTURE_SPEC` §9.5/§10),
    /// not unobserved: `Esc`/`Ctrl-C` interrupt, `Ctrl-D`/`Ctrl-Q` exit. This replaces the old
    /// `unobserved_bindings_are_held_not_invented` test, which asserted those keys mapped to
    /// `None` — true only while the binding was believed unobserved.
    #[test]
    fn operator_specified_interrupt_and_exit_bindings_are_mapped() {
        assert_eq!(composer_key(Key::ESC), Some(ComposerKey::Interrupt));
        assert_eq!(composer_key(Key::CTRL_C), Some(ComposerKey::InterruptExit));
        assert_eq!(composer_key(Key::CTRL_D), Some(ComposerKey::ExitIfEmpty));
        assert_eq!(composer_key(Key::CTRL_Q), Some(ComposerKey::Exit));
        // They are composer/global bindings, never dialog ones — except `Ctrl-C` (T-38): while a
        // dialog is open it answers `no` (the `Esc`/Cancel intent) instead of killing the app.
        assert_eq!(dialog_key(Key::CTRL_C), Some(DialogKey::Cancel));
        assert_eq!(dialog_key(Key::CTRL_D), None);
        assert_eq!(dialog_key(Key::CTRL_Q), None);
    }

    /// T-49: the settings spelling parses to exactly the pinned keys, and a binding round-trips
    /// through its label for the ordinary keys the hints advertise.
    #[test]
    fn binding_names_parse() {
        assert_eq!(Key::parse("ctrl+c"), Some(Key::CTRL_C));
        assert_eq!(Key::parse("ctrl+C"), Some(Key::CTRL_C));
        assert_eq!(Key::parse("Shift+Tab"), Some(Key::SHIFT_TAB));
        assert_eq!(Key::parse("backtab"), Some(Key::SHIFT_TAB));
        assert_eq!(Key::parse("ESC"), Some(Key::ESC));
        assert_eq!(Key::parse("ctrl+x").map(Key::label).as_deref(), Some("^X"));
        assert_eq!(
            Key::parse("alt+j").map(Key::label).as_deref(),
            Some("alt+j")
        );
        assert_eq!(Key::parse("ctrl+").map(Key::label).as_deref(), None);
        assert_eq!(Key::parse("shift+a").map(Key::label).as_deref(), None);
        assert_eq!(Key::parse("f13"), None);
    }

    /// #550: the copy-source chord is bound, and it did NOT steal the interrupt key. A legacy
    /// (non-CSI-u) terminal reports `ctrl+shift+c` as a bare `0x03` — indistinguishable from
    /// `Ctrl-C` — so the shifted binding can only ever match where the terminal distinguishes the
    /// two; `Ctrl-C` keeps its interrupt meaning everywhere.
    #[test]
    fn ctrl_shift_c_copies_the_last_answer_source() {
        let map = Keymap::defaults();
        assert_eq!(
            map.composer(Key::CTRL_SHIFT_C),
            Some(ComposerKey::CopySource)
        );
        assert_eq!(map.composer(Key::CTRL_C), Some(ComposerKey::InterruptExit));
        // The action is reachable as a settings override name, like every other action.
        assert_eq!(
            ComposerKey::parse("copy-source"),
            Some(ComposerKey::CopySource)
        );
        assert_eq!(
            ComposerKey::parse("copy_source"),
            Some(ComposerKey::CopySource)
        );
        // And the primary binding is discoverable from the action, so a hint derives from it.
        assert_eq!(
            map.composer_binding(ComposerKey::CopySource),
            Some(Key::CTRL_SHIFT_C)
        );
    }

    /// T-49: a composer override moves the key AND retires both the key's old action and the
    /// action's old key — one action per key.
    #[test]
    fn composer_override_rebinds_the_action_to_the_new_key() {
        let mut keymap = Keymap::defaults();
        keymap
            .apply_composer_override("cycle-mode", Some("ctrl+g"))
            .expect("cycle-mode override");
        let ctrl_g = Key::parse("ctrl+g").expect("ctrl+g");
        assert_eq!(keymap.composer(ctrl_g), Some(ComposerKey::CycleMode));
        assert_eq!(keymap.composer(Key::SHIFT_TAB), None);
        assert_eq!(
            keymap.composer(Key::CTRL_C),
            Some(ComposerKey::InterruptExit)
        );

        // Binding an action onto a key another action owns retires that action.
        keymap
            .apply_composer_override("interrupt", Some("ctrl+c"))
            .expect("interrupt override");
        assert_eq!(keymap.composer(Key::CTRL_C), Some(ComposerKey::Interrupt));
        assert_eq!(keymap.composer(Key::ESC), None);
    }

    /// T-49: `null` unbinds the action and its hint disappears; the other action's hint stays.
    #[test]
    fn composer_override_null_unbinds() {
        let mut keymap = Keymap::defaults();
        keymap
            .apply_composer_override("interrupt-exit", None)
            .expect("unbind interrupt-exit");
        assert_eq!(keymap.composer(Key::CTRL_C), None);
        let hints = keymap.composer_hints();
        assert!(
            !hints.contains("cancel"),
            "hints still name cancel: {hints}"
        );
        assert!(
            hints.contains("^D exit"),
            "hints lost the exit key: {hints}"
        );
    }

    /// T-49/T-50: the hint line is derived from the LIVE table, so a rebound exit key is advertised
    /// under its new name and the old key is gone.
    #[test]
    fn hints_follow_the_live_bindings() {
        assert_eq!(
            Keymap::defaults().composer_hints(),
            concat!(
                "\u{2191}\u{2193} scroll \u{b7} / cmds \u{b7} \u{21e5} complete \u{b7} ",
                "\u{21e7}\u{23ce}/\u{2325}\u{23ce} newline \u{b7} ",
                "^O expand \u{b7} shift+\u{21e5} mode \u{b7} ^C cancel \u{b7} ^D exit"
            )
        );
        let mut keymap = Keymap::defaults();
        keymap
            .apply_composer_override("exit-if-empty", Some("ctrl+x"))
            .expect("exit override");
        let hints = keymap.composer_hints();
        assert!(
            hints.contains("^X exit"),
            "hints did not follow the binding: {hints}"
        );
        assert!(
            !hints.contains("^D exit"),
            "hints still advertise the old key: {hints}"
        );
    }

    /// #295 U4: the idle hint line advertises the mode-cycle key that makes the composer's mode
    /// chip actionable — derived from the LIVE table like every other hint (T-50), so a rebound
    /// key is named and an unbound action disappears. (The task-list hint is the renderer's, not
    /// this one's: it is drawn only when the model has actually written a list — #295 gap 4.)
    #[test]
    fn hints_name_the_live_mode_cycle_key() {
        let defaults = Keymap::defaults().composer_hints();
        assert!(
            defaults.contains("shift+\u{21e5} mode"),
            "default hints must advertise shift+tab: {defaults}"
        );
        let mut keymap = Keymap::defaults();
        keymap
            .apply_composer_override("cycle-mode", Some("ctrl+g"))
            .expect("cycle-mode override");
        let hints = keymap.composer_hints();
        assert!(
            hints.contains("^G mode"),
            "hints did not follow the mode-cycle rebind: {hints}"
        );
        assert!(
            !hints.contains("shift+\u{21e5} mode"),
            "hints still advertise the old mode key: {hints}"
        );
        keymap
            .apply_composer_override("cycle-mode", None)
            .expect("unbind cycle-mode");
        assert!(
            !keymap.composer_hints().contains("mode"),
            "an unbound mode cycle must leave no hint: {}",
            keymap.composer_hints()
        );
    }

    /// #289 (T-48): completion is an ACTION in the table, not a raw-key path, so the T-49
    /// override surface covers it. Default `Tab` completes; a rebind moves the behaviour with the
    /// binding and leaves `Tab` inert; the footer hint follows the same table (T-50).
    #[test]
    fn tab_completion_is_an_action_that_follows_the_table() {
        // (1) declared, default-bound to Tab, and parseable like every other action.
        let km = Keymap::defaults();
        assert_eq!(km.composer(Key::TAB), Some(ComposerKey::Complete));
        assert_eq!(km.composer_bindings(ComposerKey::Complete), vec![Key::TAB]);
        assert_eq!(
            ComposerKey::parse("complete"),
            Some(ComposerKey::Complete),
            "the action must be parseable from settings"
        );
        assert_eq!(Key::parse("tab"), Some(Key::TAB));
        // It is a COMPOSER action only: the dialog keeps Tab as its amend answer (§6).
        assert_eq!(dialog_key(Key::TAB), Some(DialogKey::Amend));
        // (3) the default floor is unchanged, including the glyph the footer draws for it.
        assert!(
            km.composer_hints().contains("\u{21e5} complete"),
            "default hint: {}",
            km.composer_hints()
        );

        // (3) remapped: `ctrl+n` completes, and Tab is inert — the binding moved with the action.
        let ctrl_n = Key::parse("ctrl+n").expect("ctrl+n");
        let mut rebound = Keymap::defaults();
        rebound
            .apply_composer_override("complete", Some("ctrl+n"))
            .expect("complete override");
        assert_eq!(rebound.composer(ctrl_n), Some(ComposerKey::Complete));
        assert_eq!(
            rebound.composer(Key::TAB),
            None,
            "the old key must go inert, not keep completing"
        );
        let hints = rebound.composer_hints();
        assert!(
            hints.contains("^N complete"),
            "the hint must name the LIVE binding: {hints}"
        );
        assert!(
            !hints.contains("\u{21e5} complete"),
            "the old glyph must not be advertised after a rebind: {hints}"
        );

        // T-49: `null` unbinds the action and its hint disappears entirely.
        let mut unbound = Keymap::defaults();
        unbound
            .apply_composer_override("complete", None)
            .expect("unbind complete");
        assert_eq!(unbound.composer(Key::TAB), None);
        assert!(
            !unbound.composer_hints().contains("complete"),
            "an unbound action must leave no hint: {}",
            unbound.composer_hints()
        );
    }

    /// #295 U4: the busy footer names the key that actually interrupts the running turn, from the
    /// live table — `esc to interrupt` by default, and a rebound key under its new name.
    #[test]
    fn interrupt_hint_names_the_live_interrupt_key() {
        assert_eq!(
            Keymap::defaults().interrupt_hint().as_deref(),
            Some("esc to interrupt")
        );
        let mut keymap = Keymap::defaults();
        keymap
            .apply_composer_override("interrupt", Some("ctrl+j"))
            .expect("interrupt override");
        assert_eq!(keymap.interrupt_hint().as_deref(), Some("^J to interrupt"));
        keymap
            .apply_composer_override("interrupt", None)
            .expect("unbind interrupt");
        assert_eq!(keymap.interrupt_hint(), None);
    }

    /// #771: the context hint line is derived from the live table, exactly like the single-line
    /// hints — a rebind renames it, an unbind drops it, and the switch keeps it empty on the
    /// default one-line footer so nothing an existing frame draws moves.
    #[test]
    fn context_hints_name_the_live_keys_and_stay_empty_until_asked() {
        let mut keymap = Keymap::defaults();
        assert_eq!(keymap.context_hints(), "", "off by default");
        keymap.set_context_hints(true);
        let hints = keymap.context_hints();
        assert!(
            hints.contains("shift+\u{2193} watch agent"),
            "the agent-view hint must name its live key: {hints:?}"
        );
        assert!(hints.contains("^T tasks"), "{hints:?}");
        assert!(hints.contains("esc interrupt"), "{hints:?}");
        // A rebound key is advertised under its new chord, and an unbound action disappears.
        keymap
            .apply_composer_override("toggle-task-list", Some("ctrl+y"))
            .expect("rebind the task list");
        assert!(keymap.context_hints().contains("^Y tasks"));
        assert!(!keymap.context_hints().contains("^T tasks"));
        keymap
            .apply_composer_override("next-agent", None)
            .expect("unbind the agent view");
        assert!(!keymap.context_hints().contains("watch agent"));
        // Every entry reads a live binding, so nothing here can advertise a dead key.
        assert!(!keymap.context_hints().is_empty());
    }

    /// T-49: dialog actions are overridable through the same table.
    #[test]
    fn dialog_override_rebinds_the_action() {
        let mut keymap = Keymap::defaults();
        keymap
            .apply_dialog_override("confirm", Some("ctrl+y"))
            .expect("confirm override");
        let ctrl_y = Key::parse("ctrl+y").expect("ctrl+y");
        assert_eq!(keymap.dialog(ctrl_y), Some(DialogKey::Confirm));
        assert_eq!(keymap.dialog(Key::ENTER), None);
        assert_eq!(keymap.dialog(Key::ESC), Some(DialogKey::Cancel));
    }

    /// T-49: a bad action or key is an error naming the culprit — never a silent no-op.
    #[test]
    fn bad_overrides_are_reported() {
        let mut keymap = Keymap::defaults();
        let err = keymap
            .apply_composer_override("fly", Some("ctrl+g"))
            .expect_err("unknown action must be reported");
        assert!(err.contains("fly"), "error does not name the action: {err}");
        let err = keymap
            .apply_composer_override("cycle-mode", Some("f13"))
            .expect_err("unknown key must be reported");
        assert!(err.contains("f13"), "error does not name the key: {err}");
    }

    /// #289 (T-48): the edit/scroll cursors are table rows now, not raw `KeyCode` comparisons in
    /// the reader. The default chords are unchanged — this pins that the move to the table did not
    /// move any key.
    #[test]
    fn cursor_keys_resolve_through_the_table() {
        assert_eq!(composer_key(Key::LEFT), Some(ComposerKey::MoveLeft));
        assert_eq!(composer_key(Key::RIGHT), Some(ComposerKey::MoveRight));
        assert_eq!(composer_key(Key::CTRL_LEFT), Some(ComposerKey::WordLeft));
        assert_eq!(composer_key(Key::CTRL_RIGHT), Some(ComposerKey::WordRight));
        assert_eq!(composer_key(Key::BACKSPACE), Some(ComposerKey::DeleteBack));
        assert_eq!(composer_key(Key::DELETE), Some(ComposerKey::DeleteForward));
        assert_eq!(
            composer_key(Key::UP),
            Some(ComposerKey::PrevEntryOrScrollUp)
        );
        assert_eq!(
            composer_key(Key::DOWN),
            Some(ComposerKey::NextEntryOrScrollDown)
        );
        assert_eq!(composer_key(Key::HOME), Some(ComposerKey::HomeOrScrollTop));
        assert_eq!(composer_key(Key::END), Some(ComposerKey::EndOrScrollTail));
        assert_eq!(composer_key(Key::CTRL_END), Some(ComposerKey::ScrollTail));
        assert_eq!(composer_key(Key::PAGE_UP), Some(ComposerKey::ScrollPageUp));
        assert_eq!(
            composer_key(Key::PAGE_DOWN),
            Some(ComposerKey::ScrollPageDown)
        );
        // The agent-cycle chords still win their own keys (#387): adding the plain arrows must not
        // shadow the shift/ctrl forms.
        assert_eq!(composer_key(Key::SHIFT_UP), Some(ComposerKey::PrevAgent));
        assert_eq!(composer_key(Key::SHIFT_DOWN), Some(ComposerKey::NextAgent));
        assert_eq!(composer_key(Key::CTRL_UP), Some(ComposerKey::PrevAgent));
        assert_eq!(composer_key(Key::CTRL_DOWN), Some(ComposerKey::NextAgent));
    }

    /// #289 (T-48) acceptance 1+3: the cursor actions are nameable from settings, so the T-49
    /// override surface covers them. This is the half a raw `KeyCode` comparison could never pass.
    #[test]
    fn cursor_actions_parse_from_settings() {
        assert_eq!(ComposerKey::parse("move-left"), Some(ComposerKey::MoveLeft));
        assert_eq!(ComposerKey::parse("move_left"), Some(ComposerKey::MoveLeft));
        assert_eq!(
            ComposerKey::parse("word-right"),
            Some(ComposerKey::WordRight)
        );
        assert_eq!(
            ComposerKey::parse("scroll-page-up"),
            Some(ComposerKey::ScrollPageUp)
        );
        assert_eq!(
            ComposerKey::parse("prev-entry-or-scroll-up"),
            Some(ComposerKey::PrevEntryOrScrollUp)
        );
        assert_eq!(ComposerKey::parse("fly"), None);
    }

    /// #289 (T-48) acceptance 1: a remapped cursor action fires on the NEW key and the old key goes
    /// inert — the test that fails if the reader kept its raw-key path.
    #[test]
    fn a_remapped_cursor_action_moves_with_its_binding() {
        let mut keymap = Keymap::defaults();
        keymap
            .apply_composer_override("move-left", Some("ctrl+j"))
            .expect("move-left override");
        let ctrl_j = Key::parse("ctrl+j").expect("ctrl+j");
        assert_eq!(keymap.composer(ctrl_j), Some(ComposerKey::MoveLeft));
        assert_eq!(
            keymap.composer(Key::LEFT),
            None,
            "the old caret key still resolves after the action moved — a second binding survived"
        );
        // The neighbouring actions are untouched by the remap.
        assert_eq!(keymap.composer(Key::RIGHT), Some(ComposerKey::MoveRight));
        // `null` unbinds it entirely.
        keymap
            .apply_composer_override("move-left", None)
            .expect("unbind");
        assert_eq!(keymap.composer(ctrl_j), None);
    }

    /// #289 (T-48): the pointer lives in the same table, and resolves on the KIND alone — which is
    /// what makes one action reachable from any report carrying that kind, whatever button the
    /// terminal put in it (acceptance 2 for the mouse).
    #[test]
    fn the_pointer_resolves_through_the_table() {
        let keymap = Keymap::defaults();
        assert_eq!(
            keymap.pointer(PointerKind::ScrollUp),
            Some(PointerAction::ScrollUp)
        );
        assert_eq!(
            keymap.pointer(PointerKind::ScrollDown),
            Some(PointerAction::ScrollDown)
        );
        assert_eq!(
            keymap.pointer(PointerKind::Press),
            Some(PointerAction::Press)
        );
        assert_eq!(keymap.pointer(PointerKind::Drag), Some(PointerAction::Drag));
        assert_eq!(
            keymap.pointer(PointerKind::Release),
            Some(PointerAction::Release)
        );
        // Every action has a row, so each is reachable from the kind that reports it. The wheel's
        // kinds carry no button at all; `Press`/`Drag`/`Release` correspond to the LEFT-button
        // kinds, because that button gate lives in the reader's translation (#343's left-only
        // selection), not in this table — so the gate moves no behaviour into a component rule.
        for action in [
            PointerAction::ScrollUp,
            PointerAction::ScrollDown,
            PointerAction::Press,
            PointerAction::Drag,
            PointerAction::Release,
        ] {
            assert!(
                keymap.pointer_binding(action).is_some(),
                "no pointer kind reaches {action:?} — the table is missing a row"
            );
        }
    }

    /// #289 (T-48): a pointer action is remappable and unbindable like a key action, so the T-49
    /// surface covers the mouse too. A remap moves the KIND, and an unbound action resolves to
    /// `None` — the reader then does nothing, which is the honest "not bound" behaviour.
    #[test]
    fn a_remapped_pointer_action_moves_with_its_kind() {
        let mut keymap = Keymap::defaults();
        keymap
            .apply_pointer_override("scroll-up", Some("press"))
            .expect("scroll-up override");
        assert_eq!(
            keymap.pointer(PointerKind::Press),
            Some(PointerAction::ScrollUp),
            "the press kind did not take over scroll-up"
        );
        assert_eq!(
            keymap.pointer(PointerKind::ScrollUp),
            None,
            "the wheel still scrolled after scroll-up moved — the old kind kept the action"
        );
        keymap
            .apply_pointer_override("scroll-up", None)
            .expect("unbind");
        assert_eq!(keymap.pointer(PointerKind::Press), None);
        let err = keymap
            .apply_pointer_override("teleport", Some("press"))
            .expect_err("an unknown pointer action must be reported");
        assert!(err.contains("teleport"), "error does not name it: {err}");
        let err = keymap
            .apply_pointer_override("press", Some("left"))
            .expect_err("an unknown pointer kind must be reported");
        assert!(err.contains("left"), "error does not name it: {err}");
    }

    /// #289 (T-48): the new key codes round-trip through the settings spelling and the hint label,
    /// so a user can name them (`"left"`, `"ctrl+end"`, …) and a hint can print them.
    #[test]
    fn cursor_key_names_round_trip() {
        assert_eq!(Key::parse("left"), Some(Key::LEFT));
        assert_eq!(Key::parse("ctrl+left"), Some(Key::CTRL_LEFT));
        assert_eq!(Key::parse("ctrl+end"), Some(Key::CTRL_END));
        assert_eq!(Key::parse("pageup"), Some(Key::PAGE_UP));
        assert_eq!(Key::parse("page-down"), Some(Key::PAGE_DOWN));
        assert_eq!(Key::parse("backspace"), Some(Key::BACKSPACE));
        assert_eq!(Key::parse("delete"), Some(Key::DELETE));
        assert_eq!(Key::LEFT.label(), "\u{2190}");
        assert_eq!(Key::CTRL_RIGHT.label(), "ctrl+\u{2192}");
        assert_eq!(Key::CTRL_END.label(), "ctrl+end");
        assert_eq!(Key::PAGE_UP.label(), "pgup");
        // A bare word is still not a character key, and an unknown name is still refused.
        assert_eq!(Key::parse("nonexistent"), None);
    }

    /// The self-map lists the live chords from [`ComposerKey::ALL`], so the list must not fall
    /// behind the enum: every action's `name()` must parse back to that same action, and every
    /// action must appear once.
    #[test]
    fn every_action_name_is_reachable_from_all() {
        let mut seen = Vec::new();
        for action in ComposerKey::ALL {
            assert_eq!(
                ComposerKey::parse(action.name()),
                Some(*action),
                "name `{}` does not parse back to its own action",
                action.name()
            );
            assert!(
                !seen.contains(action),
                "`{}` is listed twice",
                action.name()
            );
            seen.push(*action);
        }
        // `parse` also accepts the underscored spelling; the map only ever emits the dashed one,
        // so a row is valid settings text either way.
        assert_eq!(
            ComposerKey::parse("delete_word_back"),
            Some(ComposerKey::DeleteWordBack)
        );
        assert_eq!(
            ComposerKey::parse("delete-word-back"),
            Some(ComposerKey::DeleteWordBack)
        );
    }
}
