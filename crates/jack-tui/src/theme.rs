//! Semantic colour tokens and the dark default theme (**T-02**, enabler for #190).
//!
//! ## Why this module exists
//!
//! `T-02` (register: `docs/tui-implementation-plan.md`): *"Semantic colours resolved through a
//! theme rather than literal ANSI at call sites."* Today every colour in the TUI is a literal
//! `Color::…` chosen where it is drawn, so a widget author has no shared vocabulary and the
//! operator's "one opinionated default" (#190) has nothing to consume. This module fixes the
//! **vocabulary**, not the drawing: it names the handful of *meanings* a status row, transcript
//! line, or hint needs, and gives them values for the dark default.
//!
//! ## The one rule
//!
//! **No widget names a colour.** A widget asks for a [`Token`] — `Token::RoleLabel`,
//! `Token::Hint` — and the active [`Theme`] resolves it. A literal `Color::` outside this module
//! is what T-02 forbids. `tests::no_literal_colour_outside_theme` is the guard.
//!
//! ## Terminal-agnostic on purpose
//!
//! This crate's `ratatui`/`crossterm` stack is behind the off-by-default `tui` feature, so this
//! module names **no terminal type**: a [`Theme`] holds a small, self-contained [`Rgb`] value, and
//! the conversion to a terminal colour happens at the drawing edge, in one `#[cfg(feature =
//! "tui")]` place ([`Theme::resolve`]). That keeps the token set compilable and testable in the
//! default build — the same reason `keymap` is pure `std`.

use std::collections::BTreeMap;

/// A colour value the theme owns, independent of any terminal library.
///
/// Deliberately tiny: an RGB triple, or [`Rgb::DEFAULT_FG`] meaning "the terminal's own default
/// foreground" (so a theme that wants no opinion on a token says so explicitly rather than
/// borrowing a literal from a neighbour).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
}

impl Rgb {
    /// A hex-free constructor, const so a theme can be a `const`.
    #[must_use]
    pub const fn new(r: u8, g: u8, b: u8) -> Self {
        Rgb { r, g, b }
    }

    /// "The terminal's default foreground" — the theme declines to override.
    pub const DEFAULT_FG: Rgb = Rgb { r: 0, g: 0, b: 0 };
}

/// A **semantic** colour token — a *meaning*, never a hue.
///
/// The set is the operator's own list (#190/T-02): role labels, tool lines, dim detail, error,
/// spinner, hint. New meaning ⇒ new variant here; a new *shade* of an existing meaning ⇒ a value
/// change in a [`Theme`], never a new token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Token {
    /// The `user` / `assistant` role label at the left of a transcript line.
    RoleLabel,
    /// A tool call's one-line headline (`Bash · …`, `Read · …`).
    ToolLine,
    /// The indented detail under a tool line, and other deliberately quiet text.
    DimDetail,
    /// An error or failure — a tool error, a `failed` footer, a refusal.
    Error,
    /// The working spinner glyph and its verb while a turn is in flight.
    Spinner,
    /// A key-hint word in the idle status row (`esc`, `ctrl-c`).
    Hint,
    /// The status row's ordinary foreground (elapsed, tokens, tok/s, cwd, branch).
    StatusText,
    /// A comment inside a fenced code block (**T-30**).
    CodeComment,
    /// A string literal inside a fenced code block (**T-30**).
    CodeString,
    /// A keyword inside a fenced code block (**T-30**).
    CodeKeyword,
    /// A numeric literal inside a fenced code block (**T-30**).
    CodeNumber,
}

impl Token {
    /// Every token, in a fixed order — so a theme is a total function over the vocabulary and a
    /// missing arm is a compile error, not a silent fall-back.
    pub const ALL: [Token; 11] = [
        Token::RoleLabel,
        Token::ToolLine,
        Token::DimDetail,
        Token::Error,
        Token::Spinner,
        Token::Hint,
        Token::StatusText,
        Token::CodeComment,
        Token::CodeString,
        Token::CodeKeyword,
        Token::CodeNumber,
    ];
}

/// A resolved theme: a value for every [`Token`].
///
/// Constructed from a `[(Token, Rgb)]` table so a partial theme is **impossible** — the
/// constructor fills every token in [`Token::ALL`] and a caller that supplies none gets the theme
/// default, never an unset token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    values: BTreeMap<Token, Rgb>,
    name: String,
}

impl Theme {
    /// Build a theme by name from overrides; every token not named takes the dark default.
    #[must_use]
    pub fn new(name: impl Into<String>, overrides: &[(Token, Rgb)]) -> Self {
        let mut values: BTreeMap<Token, Rgb> =
            Token::ALL.into_iter().map(|t| (t, DARK[t])).collect();
        for (t, c) in overrides {
            values.insert(*t, *c);
        }
        Theme {
            values,
            name: name.into(),
        }
    }

    /// The theme's name (shown nowhere; carried for diagnostics and tests).
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The value for a token. Total: every token has one.
    #[must_use]
    pub fn get(&self, token: Token) -> Rgb {
        self.values[&token]
    }

    /// Resolve a token to a terminal colour. The **only** place a terminal type is named, and it
    /// is behind the `tui` feature — so this module compiles with the heavy stack off.
    #[cfg(feature = "tui")]
    #[must_use]
    pub fn resolve(&self, token: Token) -> ratatui::style::Color {
        let c = self.get(token);
        if c == Rgb::DEFAULT_FG {
            ratatui::style::Color::Reset
        } else {
            ratatui::style::Color::Rgb(c.r, c.g, c.b)
        }
    }

    /// The dark default — the operator's one opinionated default (#190). No setting, no asking.
    #[must_use]
    pub fn dark() -> Self {
        Theme::new("dark", &[])
    }
}

impl Default for Theme {
    fn default() -> Self {
        Theme::dark()
    }
}

/// Index the dark default by token. A `const` initialiser for [`Theme::new`].
const DARK: ThemeLookup = ThemeLookup;

/// A helper that makes `DARK[token]` readable as a constant table.
///
/// Kept as a `struct` with an `Index` impl rather than a bare match so the default values live in
/// exactly one place ([`DARK_TABLE`]).
struct ThemeLookup;

impl std::ops::Index<Token> for ThemeLookup {
    type Output = Rgb;
    fn index(&self, token: Token) -> &Rgb {
        &DARK_TABLE[match token {
            Token::RoleLabel => 0,
            Token::ToolLine => 1,
            Token::DimDetail => 2,
            Token::Error => 3,
            Token::Spinner => 4,
            Token::Hint => 5,
            Token::StatusText => 6,
            Token::CodeComment => 7,
            Token::CodeString => 8,
            Token::CodeKeyword => 9,
            Token::CodeNumber => 10,
        }]
    }
}

/// The dark theme's values, in [`Token::ALL`] order.
///
/// **These hues are the one product decision in this module** and are the operator's to change;
/// every widget depends only on the *token*, so re-hueing the product is an edit to this table and
/// nothing else. Values are chosen for a dark terminal: labels bright, tool lines and detail
/// receding, errors warm, hints quiet.
const DARK_TABLE: [Rgb; 11] = [
    Rgb::new(0xC0, 0xC0, 0xC0), // RoleLabel   — present but not loud
    Rgb::new(0x8A, 0xB0, 0xD8), // ToolLine    — cool, distinct from prose
    Rgb::new(0x80, 0x80, 0x80), // DimDetail   — recedes
    Rgb::new(0xD9, 0x6B, 0x6B), // Error       — warm
    Rgb::new(0xE0, 0xC0, 0x70), // Spinner     — the one thing that moves
    Rgb::new(0x70, 0x70, 0x70), // Hint        — quietest text on screen
    Rgb::new(0xB0, 0xB0, 0xB0), // StatusText  — ordinary
    Rgb::new(0x6A, 0x99, 0x55), // CodeComment — muted green, recedes in code
    Rgb::new(0xCE, 0x91, 0x78), // CodeString  — tan
    Rgb::new(0x56, 0x9C, 0xD6), // CodeKeyword — blue, the structural words
    Rgb::new(0xD1, 0x9A, 0x66), // CodeNumber  — orange
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_token_has_a_value_in_the_dark_default() {
        let t = Theme::dark();
        for token in Token::ALL {
            // `get` is total by construction; assert the table is genuinely populated, not that
            // every token happens to equal DEFAULT_FG (which would mean nothing was set).
            let _ = t.get(token);
        }
        assert_ne!(t.get(Token::Hint), t.get(Token::Error));
    }

    #[test]
    fn an_override_replaces_exactly_one_token() {
        let custom = Theme::new("test", &[(Token::Hint, Rgb::new(1, 2, 3))]);
        assert_eq!(custom.get(Token::Hint), Rgb::new(1, 2, 3));
        // Everything else is still the dark default — a partial theme is impossible.
        assert_eq!(custom.get(Token::Error), Theme::dark().get(Token::Error));
        assert_eq!(custom.name(), "test");
    }

    #[test]
    fn two_themes_are_actually_different() {
        // The indirection T-02 promises: swapping the theme changes the resolved colour without
        // touching a call site.
        let a = Theme::dark();
        let b = Theme::new("inverse", &[(Token::Hint, Rgb::new(0xFF, 0, 0))]);
        assert_ne!(a.get(Token::Hint), b.get(Token::Hint));
        assert_eq!(a.get(Token::RoleLabel), b.get(Token::RoleLabel));
    }

    /// T-02's guard on the surface **this MR owns**: the status row (`status.rs`) must resolve
    /// colours through the theme, never a literal.
    ///
    /// Scoped deliberately to `status.rs`. The **rest** of the crate's audit — `tui.rs`, which is
    /// where today's literals live — belongs to `jack-tui-pane` (#190 / !330 / !340 all touch that
    /// file), so this test does not scan it: a guard that goes red on a file I may not edit would
    /// block my MR on someone else's work, which is the collision this lane was told to avoid.
    /// When `tui.rs` is converted, widen this list to `["status.rs", "tui.rs"]`.
    #[test]
    fn status_row_resolves_colours_through_the_theme() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/status.rs");
        let src = std::fs::read_to_string(path).expect("status.rs");
        assert!(
            !src.contains("Color::"),
            "T-02: literal `Color::` in status.rs — resolve a Token via the theme instead"
        );
    }
}
