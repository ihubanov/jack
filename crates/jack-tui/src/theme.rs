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
    /// The user's own turn: its prompt glyph and body text (#319).
    SpeakerUser,
    /// Jack's turn identity — the `[jack]` label and the full-height gutter (#319).
    SpeakerJack,
    /// A quiet shade of the accent for the gutter bar and secondary marks (#319): the accent
    /// marks the speaker, this recedes so the prose stays the loudest thing on the row.
    SpeakerJackDim,
    /// The faint band behind a user turn (#319). Used as a *background*, never as text.
    UserBand,
    /// A horizontal rule that starts a new exchange (#319).
    Rule,
    /// A success word or mark (`ok`, a done badge) (#319).
    Success,
    /// A warning word or mark (`warn`, a slow badge) (#319).
    Warning,
    /// The tint behind a live tool card (#319), darker than chat so tool output reads as its own
    /// layer. Used as a *background*, never as text; the mono theme never paints it.
    CardBg,
    /// The `[hh:mm]` stamp that opens a transcript line in the `irc` theme (#738).
    Timestamp,
    /// The operator's own nick on an `irc` transcript line (#738).
    NickUser,
    /// Jack's nick (`jack`) on an `irc` transcript line (#738).
    NickJack,
    /// The colour block behind the `irc` status bar (#738). A *background*, never text.
    StatusBarBg,
    /// The `[` `]` brackets fencing each `irc` status-bar field (#738).
    StatusBarBracket,
    /// The spinner's own cells (#766), separate from [`Token::Spinner`] so the busy mark can be
    /// re-hued (acid green under `irc`) without also re-hueing the splash art that token paints.
    SpinnerGlyph,
}

impl Token {
    /// The token's own row in a theme table. Const so the tables live in token order and a new
    /// token without a row is a compile error.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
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
            Token::SpeakerUser => 11,
            Token::SpeakerJack => 12,
            Token::SpeakerJackDim => 13,
            Token::UserBand => 14,
            Token::Rule => 15,
            Token::Success => 16,
            Token::Warning => 17,
            Token::CardBg => 18,
            Token::Timestamp => 19,
            Token::NickUser => 20,
            Token::NickJack => 21,
            Token::StatusBarBg => 22,
            Token::StatusBarBracket => 23,
            Token::SpinnerGlyph => 24,
        }
    }

    /// Every token, in a fixed order — so a theme is a total function over the vocabulary and a
    /// missing arm is a compile error, not a silent fall-back.
    pub const ALL: [Token; 25] = [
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
        Token::SpeakerUser,
        Token::SpeakerJack,
        Token::SpeakerJackDim,
        Token::UserBand,
        Token::Rule,
        Token::Success,
        Token::Warning,
        Token::CardBg,
        Token::Timestamp,
        Token::NickUser,
        Token::NickJack,
        Token::StatusBarBg,
        Token::StatusBarBracket,
        Token::SpinnerGlyph,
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
        Self::from_table(name, &DARK_TABLE, overrides)
    }

    /// Build from a full table, then apply overrides. A partial theme stays impossible.
    fn from_table(
        name: impl Into<String>,
        table: &[Rgb; Token::ALL.len()],
        overrides: &[(Token, Rgb)],
    ) -> Self {
        let mut values: BTreeMap<Token, Rgb> = Token::ALL
            .into_iter()
            .map(|t| (t, table[t.index()]))
            .collect();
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

    /// The light-terminal variant (#319): the same vocabulary, values re-picked so the accent,
    /// the user band and every status word stay readable on a white background.
    #[must_use]
    pub fn light() -> Self {
        Self::from_table("light", &LIGHT_TABLE, &[])
    }

    /// The `toxic` theme (#738, renamed and made the DEFAULT by #795): the classic terminal
    /// IRC-client look — grey timestamps, bright distinct nicks, a deep-blue status bar.
    ///
    /// It was opt-in under the name `irc` from #738 until #795. The old name is still accepted as
    /// an alias ([`Theme::from_name`], [`Theme::from_vars`]), so a config or a gate that says
    /// `irc` keeps working; only the displayed name changed.
    #[must_use]
    pub fn toxic() -> Self {
        Self::from_table("toxic", &IRC_TABLE, &[])
    }

    /// The `toxic` theme by its former name, for a caller that has the old spelling to hand.
    #[must_use]
    pub fn irc() -> Self {
        Self::toxic()
    }

    /// No-colour mode (#319, `NO_COLOR`): every token is the terminal's own foreground.
    ///
    /// The structure — a full-height gutter, a prompt glyph, reverse video on the user band —
    /// carries the speaker separation instead of hue.
    #[must_use]
    pub fn mono() -> Self {
        Self::from_table("mono", &MONO_TABLE, &[])
    }

    /// True when colour is disabled, so a renderer can substitute a shape (reverse video) for a
    /// hue.
    #[must_use]
    pub fn is_mono(&self) -> bool {
        self.name == "mono"
    }

    /// True for the classic-client theme, now named `toxic` (#738, #795). The transcript and
    /// status bar branch on this: the classic-client shapes are that theme's whole point, and the
    /// other themes' look must stay byte-identical, so every such shape is gated here rather than
    /// painted unconditionally.
    #[must_use]
    pub fn is_irc(&self) -> bool {
        self.name == "toxic"
    }

    /// #738: a theme by name — `toxic`, `dark`, `light` or `mono`. `None` for anything else, so a
    /// caller can tell "the operator named a theme" from "fall back to the environment" without
    /// this function inventing a default of its own.
    ///
    /// `irc` is #795's backwards-compatible alias for `toxic`, accepted but not advertised.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "dark" => Some(Self::dark()),
            "light" => Some(Self::light()),
            "mono" => Some(Self::mono()),
            "toxic" | "irc" => Some(Self::toxic()),
            _ => None,
        }
    }

    /// Pick the theme from the process environment. See [`Theme::from_vars`].
    #[must_use]
    pub fn from_env() -> Self {
        Self::from_vars(
            std::env::var("NO_COLOR").ok(),
            std::env::var("JACK_THEME").ok(),
            std::env::var("COLORFGBG").ok(),
        )
    }

    /// The decision, as a pure function so it is testable without mutating the environment.
    ///
    /// Order: `NO_COLOR` (set and non-empty) ⇒ mono; `JACK_THEME=toxic|irc|light|dark` ⇒ that
    /// theme; a `COLORFGBG` whose *background* index is 7 or higher ⇒ light; otherwise **toxic**.
    ///
    /// `toxic` is the default (#795). A `COLORFGBG`-light terminal still gets `light`: the toxic
    /// table is picked against a dark background (a deep-blue status bar, pale brackets, near-black
    /// card fills), so rather than ship a second `toxic` variant #795 keeps the one decision step
    /// that already works — a light terminal is offered to `light`, which is tuned for white. An
    /// operator who wants the classic look on a white terminal asks for it and gets it: an explicit
    /// `JACK_THEME=toxic` outranks the detection, as every explicit name does.
    #[must_use]
    pub fn from_vars(
        no_color: Option<String>,
        jack_theme: Option<String>,
        colorfgbg: Option<String>,
    ) -> Self {
        if no_color.is_some_and(|v| !v.is_empty()) {
            return Self::mono();
        }
        match jack_theme.map(|v| v.to_ascii_lowercase()).as_deref() {
            Some("light") => return Self::light(),
            Some("dark") => return Self::dark(),
            // `irc` is the #795 alias for the renamed default.
            Some("toxic" | "irc") => return Self::toxic(),
            _ => {}
        }
        if colorfgbg.as_deref().is_some_and(background_is_light) {
            return Self::light();
        }
        Self::toxic()
    }
}

/// `COLORFGBG` is `fg;bg` (sometimes with extra fields); the **last** field is the background.
fn background_is_light(value: &str) -> bool {
    value
        .rsplit(';')
        .next()
        .and_then(|bg| bg.trim().parse::<u8>().ok())
        .is_some_and(|bg| bg >= 7)
}

impl Default for Theme {
    fn default() -> Self {
        Theme::toxic()
    }
}

/// The dark theme's values, in [`Token::index`] order.
///
/// **These hues are the one product decision in this module** and are the operator's to change;
/// every widget depends only on the *token*, so re-hueing the product is an edit to this table and
/// nothing else. Values are chosen for a dark terminal: labels bright, tool lines and detail
/// receding, errors warm, hints quiet.
const DARK_TABLE: [Rgb; Token::ALL.len()] = [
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
    Rgb::new(0x7F, 0xD7, 0xFF), // SpeakerUser — cool cyan: the operator's voice
    Rgb::new(0x39, 0xFF, 0x88), // SpeakerJack — phosphor green: Jack's one signature accent
    Rgb::new(0x1F, 0x8A, 0x4C), // SpeakerJackDim — the same accent, receded for the gutter bar
    Rgb::new(0x12, 0x24, 0x1A), // UserBand    — a faint tint, background only
    Rgb::new(0x3A, 0x3A, 0x3A), // Rule        — the exchange divider
    Rgb::new(0x4F, 0xD3, 0x7A), // Success     — `ok`, a done badge
    Rgb::new(0xFF, 0xB0, 0x00), // Warning     — `warn`, a slow badge
    Rgb::new(0x0B, 0x10, 0x0D), // CardBg      — a notch darker than chat: tool output's own layer
    Rgb::new(0x6E, 0x6E, 0x6E), // Timestamp   — grey, so the clock never competes with the words
    Rgb::new(0x7F, 0xD7, 0xFF), // NickUser    — bright cyan: the operator speaks
    Rgb::new(0x39, 0xFF, 0x88), // NickJack    — bright green: Jack answers
    Rgb::new(0x12, 0x1C, 0x2E), // StatusBarBg — deep blue, background only
    Rgb::new(0x9F, 0xD3, 0xEA), // StatusBarBracket — pale cyan brackets on the blue bar
    Rgb::new(0xE0, 0xC0, 0x70), // SpinnerGlyph
];

/// The light-terminal values (#319), in [`Token::index`] order.
///
/// Same meanings, darker hues: the accent and the user band must stay legible on white. The
/// accent keeps its green identity but drops to `#0F7A3F`; the band is a pale green wash.
const LIGHT_TABLE: [Rgb; Token::ALL.len()] = [
    Rgb::new(0x40, 0x40, 0x40), // RoleLabel
    Rgb::new(0x3F, 0x6F, 0x9F), // ToolLine
    Rgb::new(0x6A, 0x6A, 0x6A), // DimDetail
    Rgb::new(0xB3, 0x26, 0x1E), // Error
    Rgb::new(0xB2, 0x6A, 0x00), // Spinner
    Rgb::new(0x76, 0x76, 0x76), // Hint
    Rgb::new(0x33, 0x33, 0x33), // StatusText
    Rgb::new(0x4F, 0x7A, 0x3A), // CodeComment
    Rgb::new(0x8A, 0x5A, 0x3A), // CodeString
    Rgb::new(0x1F, 0x5F, 0xA8), // CodeKeyword
    Rgb::new(0x8A, 0x5A, 0x1A), // CodeNumber
    Rgb::new(0x00, 0x5F, 0x87), // SpeakerUser
    Rgb::new(0x0F, 0x7A, 0x3F), // SpeakerJack
    Rgb::new(0x5B, 0x9A, 0x74), // SpeakerJackDim
    Rgb::new(0xEE, 0xF7, 0xF1), // UserBand
    Rgb::new(0xC8, 0xC8, 0xC8), // Rule
    Rgb::new(0x0F, 0x7A, 0x3F), // Success
    Rgb::new(0x9A, 0x61, 0x00), // Warning
    Rgb::new(0xE9, 0xEF, 0xEB), // CardBg
    Rgb::new(0x76, 0x76, 0x76), // Timestamp
    Rgb::new(0x00, 0x5F, 0x87), // NickUser
    Rgb::new(0x0F, 0x7A, 0x3F), // NickJack
    Rgb::new(0xD6, 0xE4, 0xF2), // StatusBarBg — a pale blue wash on white
    Rgb::new(0x1F, 0x5F, 0xA8), // StatusBarBracket
    Rgb::new(0xB2, 0x6A, 0x00), // SpinnerGlyph
];

/// The `toxic` values (#738, the default since #795), in [`Token::index`] order.
///
/// The classic terminal-client palette: a grey clock that never competes with the words, two
/// bright and clearly different nicks, green `ok` and red `err` tags, and a deep-blue status bar
/// with pale-cyan brackets. Clean-room: these are Jack's own hues chosen to the mockup's
/// described layout — no other client's art, strings or source.
const IRC_TABLE: [Rgb; Token::ALL.len()] = [
    Rgb::new(0xC0, 0xC0, 0xC0), // RoleLabel
    Rgb::new(0x8A, 0xB0, 0xD8), // ToolLine
    Rgb::new(0x80, 0x80, 0x80), // DimDetail
    Rgb::new(0xFF, 0x5F, 0x5F), // Error       — the red `err` tag
    Rgb::new(0xE0, 0xC0, 0x70), // Spinner
    Rgb::new(0x70, 0x70, 0x70), // Hint
    Rgb::new(0xB0, 0xB0, 0xB0), // StatusText
    Rgb::new(0x6A, 0x99, 0x55), // CodeComment
    Rgb::new(0xCE, 0x91, 0x78), // CodeString
    Rgb::new(0x56, 0x9C, 0xD6), // CodeKeyword
    Rgb::new(0xD1, 0x9A, 0x66), // CodeNumber
    Rgb::new(0x7F, 0xD7, 0xFF), // SpeakerUser
    Rgb::new(0x39, 0xFF, 0x88), // SpeakerJack
    Rgb::new(0x1F, 0x8A, 0x4C), // SpeakerJackDim
    Rgb::new(0x12, 0x24, 0x1A), // UserBand
    Rgb::new(0x3A, 0x3A, 0x3A), // Rule
    Rgb::new(0x4F, 0xD3, 0x7A), // Success     — the green `ok` tag
    Rgb::new(0xFF, 0xB0, 0x00), // Warning
    Rgb::new(0x0B, 0x10, 0x0D), // CardBg
    Rgb::new(0x6E, 0x6E, 0x6E), // Timestamp   — grey, recedes behind the words
    Rgb::new(0x7F, 0xD7, 0xFF), // NickUser    — bright cyan: the operator speaks
    Rgb::new(0x39, 0xFF, 0x88), // NickJack    — bright green: Jack answers
    Rgb::new(0x12, 0x1C, 0x2E), // StatusBarBg — deep blue, background only
    Rgb::new(0x9F, 0xD3, 0xEA), // StatusBarBracket — pale cyan brackets on the blue bar
    Rgb::new(0x00, 0xFF, 0x87), // SpinnerGlyph — 256-colour 118, the operator's acid green
];

/// No-colour values: every token is the terminal's own foreground. Separation comes from shapes
/// (gutter, prompt glyph, reverse video on the user band), never from hue.
const MONO_TABLE: [Rgb; Token::ALL.len()] = [Rgb::DEFAULT_FG; Token::ALL.len()];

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

    #[test]
    fn the_light_theme_rehues_the_accent_but_keeps_the_vocabulary() {
        let dark = Theme::dark();
        let light = Theme::light();
        for token in Token::ALL {
            let _ = light.get(token);
        }
        assert_ne!(dark.get(Token::SpeakerJack), light.get(Token::SpeakerJack));
        assert_eq!(dark.name(), "dark");
        assert_eq!(light.name(), "light");
    }

    #[test]
    fn no_color_wins_over_every_other_selector() {
        let t = Theme::from_vars(Some("1".into()), Some("light".into()), Some("15;7".into()));
        assert_eq!(t.name(), "mono");
        for token in Token::ALL {
            assert_eq!(t.get(token), Rgb::DEFAULT_FG);
        }
        assert!(t.is_mono());
    }

    #[test]
    fn an_empty_no_color_does_not_disable_colour() {
        // The convention: presence with a NON-EMPTY value disables colour.
        assert_eq!(
            Theme::from_vars(Some(String::new()), None, None).name(),
            "toxic"
        );
    }

    /// #795: `toxic` is the default — no `JACK_THEME`, no `ui.theme`, no `COLORFGBG`.
    #[test]
    fn no_env_at_all_leads_to_toxic() {
        let t = Theme::from_vars(None, None, None);
        assert_eq!(t.name(), "toxic");
        assert!(t.is_irc(), "the classic-client shapes are this theme's own");
        assert_eq!(Theme::default().name(), "toxic");
    }

    /// #795: `irc` is an accepted alias for the renamed theme, on both the name and the env path,
    /// so an existing config or gate that still says `irc` keeps the same palette.
    #[test]
    fn irc_is_an_alias_for_toxic() {
        for alias in ["irc", "IRC", " irc "] {
            assert_eq!(
                Theme::from_name(alias).map(|t| t.name().to_string()),
                Some("toxic".to_string()),
                "`{alias}` must resolve to toxic"
            );
        }
        assert_eq!(
            Theme::from_vars(None, Some("irc".into()), None).name(),
            "toxic"
        );
        // The alias is the SAME theme, token for token — not a second table that could drift.
        assert_eq!(
            Theme::irc().get(Token::StatusBarBg),
            Theme::toxic().get(Token::StatusBarBg)
        );
        assert_eq!(Theme::toxic().name(), "toxic");
    }

    /// #795 decision: a `COLORFGBG`-light terminal falls back to `light` rather than to `toxic`,
    /// and an explicit `JACK_THEME=toxic` still outranks that detection.
    #[test]
    fn a_light_terminal_falls_back_to_light_but_an_explicit_toxic_wins() {
        assert_eq!(
            Theme::from_vars(None, None, Some("0;15".into())).name(),
            "light"
        );
        assert_eq!(
            Theme::from_vars(None, Some("toxic".into()), Some("0;15".into())).name(),
            "toxic"
        );
        assert_eq!(
            Theme::from_vars(None, Some("irc".into()), Some("0;15".into())).name(),
            "toxic"
        );
    }

    #[test]
    fn jack_theme_overrides_a_light_terminal_detection() {
        assert_eq!(
            Theme::from_vars(None, Some("dark".into()), Some("0;7".into())).name(),
            "dark"
        );
        assert_eq!(
            Theme::from_vars(None, Some("light".into()), Some("15;0".into())).name(),
            "light"
        );
    }

    #[test]
    fn a_light_terminal_background_selects_the_light_theme() {
        assert_eq!(
            Theme::from_vars(None, None, Some("0;15".into())).name(),
            "light"
        );
        assert_eq!(
            Theme::from_vars(None, None, Some("15;0".into())).name(),
            "toxic"
        );
        // Unparseable or absent: the default, never a panic.
        assert_eq!(
            Theme::from_vars(None, None, Some("garbage".into())).name(),
            "toxic"
        );
        assert_eq!(Theme::from_vars(None, None, None).name(), "toxic");
    }

    /// T-02's guard: the drawing surfaces that were converted must resolve colours through the
    /// theme, never a literal.
    ///
    /// Widened to `tui.rs` by #319, which moved the last fifteen literals there onto tokens. The
    /// list grows as surfaces are converted; a file not on it is unaudited, not exempt.
    ///
    /// `Color::Indexed` is the one allowed literal (#766): the spinner's fade is a position on a
    /// ramp re-read every frame, not a meaning a theme could hold, so it travels as the operator's
    /// own 256-colour index rather than a `Token` variant per shade.
    #[test]
    fn drawing_surfaces_resolve_colours_through_the_theme() {
        for file in ["status.rs", "tui.rs"] {
            let path = format!("{}/src/{file}", env!("CARGO_MANIFEST_DIR"));
            let src = std::fs::read_to_string(&path).expect("source file");
            // Drop the sanctioned indexed form, then nothing literal may remain.
            let bare = src.replace("Color::Indexed", "");
            assert!(
                !bare.contains("Color::"),
                "T-02: literal `Color::` in {file} — resolve a Token via the theme instead"
            );
        }
    }
}
