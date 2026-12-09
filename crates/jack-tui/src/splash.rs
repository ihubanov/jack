//! The startup splash: committed ANSI artwork, parsed into renderable rows.
//!
//! ## Why the art is a data asset
//!
//! Each mark is a committed `.ans` file produced by the generator that ships beside it, which is the
//! documented, reproducible source. The provenance note travels in each file's own header, so the
//! citation cannot be separated from the art it describes.
//!
//! ## Two marks, two families
//!
//! The default theme greets with its own shadow wordmark (`banner-jack.*`); the `irc` theme greets
//! with the operator's 4-row braille `jack` wordmark (`wordmark.*`, issue #809 note 42656). They are
//! separate families because they are separate pictures at different sizes — the default mark is 9
//! rows, the wordmark 4 — so folding them into one grid would change a pinned default frame for no
//! reason. The wordmark replaced the 28-row `toxic` brush art (#773), which cost a live conversation
//! 28 rows to repeat a mark the operator had already seen; the `wordmark.*` files are the approved
//! art embedded verbatim, and this module never re-letters them.
//!
//! ## The load animation
//!
//! While the session is LOADING the wordmark animates — a light band sweeping over it and bubbles
//! rising past its tail — and it stops dead once the load completes, leaving the wordmark static.
//! The frames are pure functions of a frame counter ([`overlay`]), so the renderer can diff and
//! repaint only what changed, and a pinned counter makes a captured frame reproducible.
//!
//! ## The three renditions per family
//!
//! `…ans` is the 256-colour primary, `….16.ans` its 16-colour fallback and `….mono.ans` a no-colour
//! fallback. All three share one grid — a fallback that spelled the wordmark differently would be a
//! different logo — so the choice is a *rendition* pick, never a *shape* pick. [`Rendition::from_env`]
//! makes that choice once, at the launch seam.
//!
//! ## Palette
//!
//! Every inked cell carries the colour index its own escape named. On the primary rendition that
//! index is drawn LITERALLY (`ESC[38;5;226m`), which is #809: the approved art stores 256-palette
//! slots, and mapping them back through theme tokens rendered the acid ramp tan. The index also
//! resolves to a token, so a theme still drives the crossing sweep and the `irc` bar. The 16-colour
//! and mono fallbacks have no 256-palette slot to be literal about (a base ANSI number read as one is
//! the wrong colour), so they keep the token and the mono files carry attributes (`ESC[2m` dim,
//! `ESC[1m` bold) instead of colour — parsed here too, so a mono frame keeps its lit/shaded split.

use crate::theme::Token;

/// The default theme's 256-colour primary rendition.
const PRIMARY: &str = include_str!("../assets/banner-jack.ans");
/// The default theme's 16-colour ANSI fallback.
const FALLBACK16: &str = include_str!("../assets/banner-jack.16.ans");
/// The default theme's mono fallback, attributes only.
const MONO: &str = include_str!("../assets/banner-jack.mono.ans");

/// The 256-colour primary rendition — the approved #809 wordmark, colour by row.
const IRC_PRIMARY: &str = include_str!("../assets/wordmark.ans");
/// The 16-colour ANSI fallback: the same grid, the acid ramp collapsed onto base ANSI.
const IRC_FALLBACK16: &str = include_str!("../assets/wordmark.16.ans");
/// The mono fallback: the same grid, no colour at all.
const IRC_MONO: &str = include_str!("../assets/wordmark.mono.ans");

/// The default mark's width in cells as drawn. A frame narrower than this clips it rather than
/// reflowing: the art is a picture, and a reflowed picture is a different picture.
pub const ART_WIDTH: usize = 76;

/// A row narrower than this gets the one-row compact mark instead of the default art, which at that
/// size would be unreadable. The boundary is INCLUSIVE — see the renderer's own note on the `<=` slip.
pub const ART_MIN_WIDTH: u16 = 46;

/// How many rows the default art occupies.
pub const ART_HEIGHT: usize = 9;

/// The wordmark's width in cells as drawn — exactly the art's own 16 columns.
pub const IRC_ART_WIDTH: usize = 16;

/// A row narrower than this gets the one-row compact mark instead of the wordmark.
pub const IRC_ART_MIN_WIDTH: u16 = 24;

/// How many rows the art occupies — the whole 4-row wordmark.
pub const IRC_ART_HEIGHT: usize = 4;

/// Chrome rows (header, rules, composer, status) a frame must still have room for on top of the
/// art. Below `IRC_ART_HEIGHT + this` the splash falls back to the compact mark.
pub const IRC_ART_CHROME: u16 = 8;

/// The shortest frame the `irc` splash draws in AT ALL, even as the one-row mark: the chrome it
/// must not steal from, plus that single row.
///
/// #809: this used to be a flat 24, which the retired 28-row art needed and the 4-row wordmark does
/// not — the flat floor suppressed an eleven-row frame that had room for the mark.
pub const MIN_SPLASH_HEIGHT: u16 = IRC_ART_CHROME + 1;

/// Blank columns between the art's right edge and the info column.
pub const INFO_GAP: u16 = 2;

/// Columns reserved to the right of the art for the `-!-` info column. Below
/// `IRC_ART_WIDTH + INFO_GAP + this` the info falls back to below the art, which costs rows but
/// never crowds the picture.
pub const INFO_COLUMN: u16 = 40;

/// The narrowest frame that still fits the art and an info column side by side.
pub const SIDE_BY_SIDE_MIN_WIDTH: u16 = IRC_ART_WIDTH as u16 + INFO_GAP + INFO_COLUMN;

/// #809: animation frames per second while the session loads. The operator's spec calls for 30; a
/// frame is cheap because only changed cells are repainted and the timer stops once loading ends.
pub const ANIM_FPS: u64 = 30;

/// #809: columns the rising bubbles use, to the RIGHT of the art. They are overlay only — the art
/// grid itself stays 16 wide, so a bubble never displaces the word.
pub const BUBBLE_COLUMNS: usize = 5;

/// #809: cells the sweep band spans, measured along its diagonal. Wide enough to read as a band of
/// light rather than a line, narrow enough that most of the word stays its own colour.
const SWEEP_WIDTH: i32 = 5;

/// #809: the colour cells inside the sweep band take — the brightest rung of the acid ramp, so the
/// band reads as light passing over the art rather than a second colour.
const SWEEP_COLOUR: u8 = 230;

/// #809: how many frames from one sweep start to the next.
const SWEEP_PERIOD: u32 = (IRC_ART_WIDTH as u32) + (IRC_ART_HEIGHT as u32) * 2 + SWEEP_WIDTH as u32;

/// #809: one bubble's rise is this many frames; the four bubbles are staggered by [`BUBBLE_STAGGER`]
/// so they form a stream rather than a rank.
const BUBBLE_PERIOD: u32 = 26;
const BUBBLE_STAGGER: u32 = 4;

/// Which rendition to draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rendition {
    /// 256-colour SGR — the primary.
    Primary,
    /// 16-colour SGR — the ANSI fallback.
    Fallback16,
    /// No colour, attributes only.
    Mono,
}

impl Rendition {
    /// Pick a rendition from the terminal's declared colour support.
    ///
    /// `NO_COLOR` (set and non-empty) wins outright, exactly as it does for the theme. Otherwise a
    /// `TERM` without `256color` gets the 16-colour fallback: a terminal that never advertised 256
    /// turns the primary's `38;5;n` into a guess if not into literal text, and the fallback is the
    /// rendition that terminal can actually render. Both are read once here, at the seam, so the
    /// renderer itself never touches the environment.
    #[must_use]
    pub fn from_env() -> Self {
        if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            return Rendition::Mono;
        }
        match std::env::var("TERM") {
            Ok(term) if term.contains("256color") => Rendition::Primary,
            // No `TERM` at all is a test or a pipe, not a crippled terminal: give it the best art.
            Err(_) => Rendition::Primary,
            Ok(_) => Rendition::Fallback16,
        }
    }
}

/// #809: whether the startup splash may draw the full art at all.
///
/// `ui.splash` (or the default, `Full`). Independent of the per-frame collapse below: `Full` still
/// yields to the one-row mark as soon as the session has text, because a tall picture above a
/// live conversation is the defect #809 reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SplashMode {
    /// The art on a fresh session, collapsing to the compact mark on the first message.
    #[default]
    Full,
    /// The one-row mark from the very first frame, on every session.
    Compact,
    /// No banner at all, ever.
    Off,
}

/// #809: how far this SESSION has gone in taking the banner down.
///
/// Distinct from `SplashMode`, which is the operator's setting: the setting says whether the art
/// may ever draw, while this records what the screen has already earned. A resumed session steps
/// `Art` -> `Compact` when its replay starts (the mark stands in for history the operator is
/// re-reading) and a live turn steps on to `Gone`, because from then the header says the name the
/// mark carried. Collapsing a resumed session straight to `Gone` is what `gate147` caught: the mark
/// it was owed at launch vanished without the operator having typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum SplashStage {
    /// The full art, on a fresh session before its first message.
    #[default]
    Art,
    /// The one-row mark: a resumed session, or an explicit `compact`.
    Compact,
    /// Nothing: the session has the operator's own turn in it.
    Gone,
}

impl SplashMode {
    /// Parse a `ui.splash` value. An unknown name is refused by the caller rather than guessed, so a
    /// typo is visible instead of silently giving the default.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "full" => Some(Self::Full),
            "compact" => Some(Self::Compact),
            "off" => Some(Self::Off),
            _ => None,
        }
    }
}

/// The token a 256-colour legend index names for the DEFAULT mark. `s` and `f` (stem/body) share
/// `SpeakerJack`; the two edge roles stay distinct from the shadow so a mono frame keeps its
/// lit/shaded/cast separation.
fn token_for_index(index: u8) -> Option<Token> {
    Some(match index {
        253 => Token::StatusText,      // lit edge
        22 => Token::SpeakerJackDim,   // shaded edge
        34 | 41 => Token::SpeakerJack, // stem, body
        28 => Token::SpeakerJackDim,   // texture
        235 => Token::Rule,            // cast shadow
        118 => Token::Success,         // acid accent
        51 => Token::NickUser,         // cool accent
        214 => Token::Spinner,         // warm accent
        _ => return None,
    })
}

/// The token a 16-colour index names for the DEFAULT mark — the same roles, collapsed onto the ANSI
/// base set.
fn token_for_index16(index: u8) -> Option<Token> {
    Some(match index {
        15 => Token::StatusText,
        2 => Token::SpeakerJackDim,
        10 => Token::SpeakerJack,
        8 => Token::Rule,
        14 => Token::NickUser,
        11 => Token::Spinner,
        _ => return None,
    })
}

/// The token a 256-colour index names for the `irc` art (#773).
///
/// The acid palette ramps dark-green shadow → toxic body → lit yellow edge, so the mapping walks the
/// same ramp: the deepest indices are the cast shadow and haze, the mid greens are the slime body,
/// the bright greens and yellows are the lit crowns, drips and fizz specks.
fn irc_token_for_index(index: u8) -> Option<Token> {
    Some(match index {
        // Shadow and haze.
        233 | 22 | 235 => Token::Rule,
        // Dim body / backdrop wash.
        240 | 244 | 236 => Token::SpeakerJackDim,
        // Body greens.
        28 | 34 | 40 | 155 => Token::SpeakerJack,
        // Brighter slime.
        46 | 82 | 118 | 154 => Token::Success,
        // Lit crowns, drip beads and fizz.
        190 | 191 | 226 | 229 | 230 => Token::Spinner,
        // Cool glints and bubbles.
        117 | 111 => Token::NickUser,
        // White highlight.
        231 | 255 => Token::StatusText,
        _ => return None,
    })
}

/// The token a 16-colour index names for the `irc` art — the same roles, collapsed.
fn irc_token_for_index16(index: u8) -> Option<Token> {
    Some(match index {
        0 | 8 => Token::Rule,
        2 => Token::SpeakerJackDim,
        10 => Token::SpeakerJack,
        14 => Token::NickUser,
        11 | 3 => Token::Spinner,
        15 | 7 => Token::StatusText,
        _ => return None,
    })
}

/// The mono rendition's attribute for a drawn glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Attr {
    /// Bold — the lit edge and every accent.
    pub bold: bool,
    /// Dim — the shaded edge, the texture and the cast shadow.
    pub dim: bool,
}

/// One drawn cell: the glyph, the colour its escape named, and the mono attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// The glyph to draw.
    pub glyph: char,
    /// The role the rendition's colour index named; `None` on an unrecognised index.
    ///
    /// The 16-colour and mono renditions draw through this, so those fallbacks keep following the
    /// active palette. The primary rendition does NOT: see [`Cell::index`].
    pub token: Option<Token>,
    /// #809: the LITERAL 256-colour index the art's own escape carried, on the primary rendition.
    ///
    /// The approved art is a picture with a fixed palette, and re-mapping its indices onto theme
    /// ROLES repainted it: the toxic art's 226 came out `Spinner` (tan) and 118 `Success` (a muted
    /// green) instead of the acid yellow-green the operator approved. The roles above are a fallback
    /// vocabulary, not a translation of the picture, so the primary rendition draws the index.
    pub index: Option<u8>,
    /// The mono attribute, always populated so the mono rendition needs no second pass.
    pub attr: Attr,
}

impl Cell {
    /// #809: the colour to draw this glyph in, `None` for the terminal's own default foreground.
    ///
    /// A **literal** index wherever the rendition carried one — the #766 literal-shade rule: an
    /// approved picture is drawn as approved, not filtered through a palette it was not drawn with.
    /// Only the 16-colour and mono fallbacks, which have no index to be literal about, resolve a
    /// theme token. The terminal type is named here rather than in `tui.rs` so the drawing surfaces
    /// stay under the T-02 no-literal-`Color::` rule.
    #[cfg(feature = "tui")]
    #[must_use]
    pub fn color(&self, theme: &crate::theme::Theme) -> Option<ratatui::style::Color> {
        if let Some(index) = self.index {
            return Some(ratatui::style::Color::Indexed(index));
        }
        self.token.map(|token| theme.resolve(token))
    }
}

/// Which family's palette an escape index is read against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    /// The default shadow wordmark.
    Default,
    /// The `irc` braille wordmark.
    Irc,
}

/// Parse a rendition into rows of cells. Header lines (`;;`) are skipped; a blank row is kept as an
/// empty row so the art keeps its vertical rhythm. A space is a transparent cell.
///
/// Attributes come from the escapes themselves (`2` = dim, `1` = bold) because the mono renditions
/// carry no colour to infer them from, and the half-block glyphs are shared by every rendition.
fn parse(text: &'static str, sixteen: bool, family: Family) -> Vec<Vec<Option<Cell>>> {
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.starts_with(";;") {
            continue;
        }
        let mut row = Vec::new();
        let mut token = None;
        // #809: the literal index the current escape carried, kept beside the role so the
        // primary rendition can draw the approved colour itself.
        let mut index = None;
        let mut attr = Attr::default();
        let mut it = line.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\u{1b}' {
                // `\u{1b}[38;5;NNNm`, `\u{1b}[0m` or an attribute like `\u{1b}[2m`.
                let mut seq = String::new();
                for d in it.by_ref() {
                    seq.push(d);
                    if d.is_ascii_alphabetic() {
                        break;
                    }
                }
                let body = seq.trim_start_matches('[');
                if body == "0" || body == "0m" {
                    token = None;
                    index = None;
                    attr = Attr::default();
                } else if let Some(rest) = body.strip_suffix('m') {
                    match rest {
                        "2" => {
                            attr = Attr {
                                bold: false,
                                dim: true,
                            }
                        }
                        "1" => {
                            attr = Attr {
                                bold: true,
                                dim: false,
                            }
                        }
                        _ => {
                            let n = rest.rsplit(';').next().and_then(|v| v.parse::<u8>().ok());
                            // Only the primary carries a 256-colour index. A 16-colour rendition's
                            // number is a base ANSI index (0..=15), which `Color::Indexed` would
                            // misread as a 256-palette slot, so those keep resolving a token.
                            index = if sixteen { None } else { n };
                            token = match (n, sixteen, family) {
                                (Some(n), true, Family::Default) => token_for_index16(n),
                                (Some(n), false, Family::Default) => token_for_index(n),
                                (Some(n), true, Family::Irc) => irc_token_for_index16(n),
                                (Some(n), false, Family::Irc) => irc_token_for_index(n),
                                (None, ..) => None,
                            };
                        }
                    }
                }
                continue;
            }
            if c == ' ' {
                row.push(None);
            } else {
                row.push(Some(Cell {
                    glyph: c,
                    token,
                    index,
                    attr,
                }));
            }
        }
        while row.last() == Some(&None) {
            row.pop();
        }
        rows.push(row);
    }
    rows
}

/// The parsed default art for `rendition`.
#[must_use]
pub fn rows(rendition: Rendition) -> Vec<Vec<Option<Cell>>> {
    let (text, sixteen) = match rendition {
        Rendition::Primary => (PRIMARY, false),
        Rendition::Fallback16 => (FALLBACK16, true),
        Rendition::Mono => (MONO, true),
    };
    let mut parsed = parse(text, sixteen, Family::Default);
    parsed.truncate(ART_HEIGHT);
    parsed
}

/// The parsed `irc` art for `rendition`, exactly [`IRC_ART_HEIGHT`] rows.
///
/// The `.ans` files end with the `-!-` info lines, which the splash draws as their own column rather
/// than as picture rows, so everything past the art height is dropped here.
#[must_use]
pub fn irc_rows(rendition: Rendition) -> Vec<Vec<Option<Cell>>> {
    let (text, sixteen) = match rendition {
        Rendition::Primary => (IRC_PRIMARY, false),
        Rendition::Fallback16 => (IRC_FALLBACK16, true),
        Rendition::Mono => (IRC_MONO, true),
    };
    let mut parsed = parse(text, sixteen, Family::Irc);
    parsed.truncate(IRC_ART_HEIGHT);
    parsed
}

/// #809: one frame of the load animation, as a sparse overlay over the static art.
///
/// Two effects, both cheap to apply and both pure functions of `frame`, so the renderer can diff a
/// frame against the last and repaint only the cells that changed:
///
/// * a light band sweeping diagonally left→right over the art, brightening the cells it crosses;
/// * up to four bubbles rising past the art's right edge, fading as they climb.
///
/// The overlay never edits the art grid itself: a swept cell keeps its glyph and only takes
/// [`SWEEP_COLOUR`], and a bubble is drawn into the `BUBBLE_COLUMNS` beside it, so the word is
/// drawn where it was drawn before.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overlay {
    /// `(column, row, colour)` for every cell the sweep lights, in art coordinates.
    pub swept: Vec<(usize, usize, u8)>,
    /// `(column, row, glyph, colour)` for every bubble, in art coordinates — `column` is already
    /// offset past the art's width.
    pub bubbles: Vec<(usize, usize, char, u8)>,
}

/// #809: the load animation's frame `frame`.
///
/// An empty overlay is a legitimate frame (nothing lit, no bubble aloft) and, under reduced motion,
/// the ONLY frame the caller ever asks for.
#[must_use]
pub fn overlay(frame: u32) -> Overlay {
    let mut out = Overlay::default();
    // The band travels along the diagonal `col - row`, from off the left edge to off the right, so
    // it crosses every row in turn and reads as light passing over the word rather than a block
    // sliding sideways.
    let band = (frame % SWEEP_PERIOD) as i32 - SWEEP_WIDTH;
    for row in 0..IRC_ART_HEIGHT {
        for col in 0..IRC_ART_WIDTH {
            let diagonal = col as i32 - row as i32;
            if (band - diagonal).abs() <= SWEEP_WIDTH / 2 {
                out.swept.push((col, row, SWEEP_COLOUR));
            }
        }
    }
    // Four bubbles, each a frame-staggered rise up the column strip beside the art. They fade from
    // the dim end of the ramp to near-white as they climb, which is what makes them bubbles.
    // Enough bubbles, spaced closely enough, that at least one is always aloft: the strip is never
    // empty for a frame, so the animation never reads as finished while the session is still loading.
    let bubbles = BUBBLE_PERIOD / BUBBLE_STAGGER + 1;
    for i in 0..bubbles {
        let age = (frame + i * BUBBLE_STAGGER) % BUBBLE_PERIOD;
        // Climb the art from its tail row to its crown, then leave.
        let span = IRC_ART_HEIGHT as u32;
        if age >= span {
            continue;
        }
        let row = IRC_ART_HEIGHT - 1 - age as usize;
        let glyph = match age {
            0 => 'o',
            1 => 'o',
            2 => '\u{b0}',
            3 => '\u{b0}',
            4 => '\u{2218}',
            _ => '\u{b7}',
        };
        // Small per-bubble wobble so the stream is not a straight column: each bubble keeps its own
        // column in the strip, so four of them read as a rising stream rather than one dot.
        let col = IRC_ART_WIDTH + (i as usize % BUBBLE_COLUMNS);
        let colour = 28 + (age as u8 % 3) * 60;
        out.bubbles.push((col, row, glyph, colour));
    }
    out
}

/// The compact one-row mark for a frame too narrow for the default art.
pub const COMPACT: &str = " \u{2591} JACK \u{2591}";

/// The compact one-row mark for a frame too narrow for the `irc` art.
pub const IRC_COMPACT: &str = " \u{2591} jack \u{2591}";

#[cfg(test)]
mod tests {
    use super::*;

    /// The `irc` grid, checked the same way as the default one: a fallback that changed shape would
    /// be a different logo.
    #[test]
    fn every_irc_rendition_has_the_same_shape() {
        let a = irc_rows(Rendition::Primary);
        let b = irc_rows(Rendition::Fallback16);
        let c = irc_rows(Rendition::Mono);
        assert_eq!(a.len(), IRC_ART_HEIGHT, "the art is {IRC_ART_HEIGHT} rows");
        assert_eq!(a.len(), b.len(), "the 16-colour fallback keeps the height");
        assert_eq!(a.len(), c.len(), "the mono fallback keeps the height");
        for (i, (ra, rb)) in a.iter().zip(&b).enumerate() {
            assert_eq!(
                ra.len(),
                rb.len(),
                "row {i} width differs between renditions"
            );
        }
    }

    #[test]
    fn the_irc_fallbacks_spell_the_same_letters() {
        let a = irc_rows(Rendition::Primary);
        for other in [irc_rows(Rendition::Fallback16), irc_rows(Rendition::Mono)] {
            for (i, (ra, ro)) in a.iter().zip(&other).enumerate() {
                let ga: Vec<char> = ra.iter().map(|c| c.map_or(' ', |c| c.glyph)).collect();
                let go: Vec<char> = ro.iter().map(|c| c.map_or(' ', |c| c.glyph)).collect();
                assert_eq!(ga, go, "row {i} differs in glyphs");
            }
        }
    }

    /// The `irc` art is exactly its advertised width, and no row is wider — a row past the frame
    /// would be clipped mid-glyph and the mark would look broken.
    #[test]
    fn the_irc_art_is_its_advertised_width() {
        let parsed = irc_rows(Rendition::Primary);
        assert!(
            parsed.iter().any(|r| r.len() == IRC_ART_WIDTH),
            "no row reaches {IRC_ART_WIDTH}"
        );
        assert!(
            parsed.iter().all(|r| r.len() <= IRC_ART_WIDTH),
            "a row exceeds {IRC_ART_WIDTH}"
        );
    }

    /// #839: the approved "regular 4 even" art, verbatim from the issue, as the single source the
    /// shipped asset must equal. Kept in the test rather than the generator so a regeneration that
    /// drifts fails here, cell by cell, instead of reaching an operator's screen.
    const APPROVED_ART: [&str; IRC_ART_HEIGHT] = [
        " \u{2830}\u{2806}         \u{28f6}   ",
        " \u{28b8}\u{2847}\u{2888}\u{28c9}\u{28d9}\u{2866}\u{2880}\u{287e}\u{2809}\u{2809} \u{28ff}\u{2874}\u{280b} ",
        " \u{28b8}\u{2847}\u{28bb}\u{28e5}\u{2874}\u{28cf}\u{2808}\u{28b7}\u{28e4}\u{28e4} \u{28ff}\u{2819}\u{28a6}\u{2840}",
        "\u{2820}\u{281e}\u{2801}             ",
    ];

    /// #839: EVERY rendition renders the approved art dot for dot.
    ///
    /// The shipped asset had drifted: an extra braille dot 7/8 (the bottom dot row) on rows 2-4 drew
    /// a horizontal line through the middle of the word and an underline beneath it. Shape tests
    /// passed throughout, because the count of rows and of inked cells never changed — only which
    /// dots were inked. So this compares the dot grid itself, which is the only thing that could
    /// have caught it.
    #[test]
    fn the_irc_art_matches_the_approved_dot_grid() {
        for rendition in [Rendition::Primary, Rendition::Fallback16, Rendition::Mono] {
            let parsed = irc_rows(rendition);
            assert_eq!(parsed.len(), IRC_ART_HEIGHT, "{rendition:?}: art height");
            for (r, expected) in APPROVED_ART.iter().enumerate() {
                // Compare per column: a rendition may drop trailing blanks, but it may never move,
                // add or lose a dot.
                for (c, want) in expected.chars().enumerate() {
                    let got = parsed[r]
                        .get(c)
                        .and_then(|cell| *cell)
                        .map(|cell| cell.glyph);
                    if want == ' ' {
                        assert!(
                            got.is_none(),
                            "{rendition:?}: row {r} col {c} should be blank, got {got:?}"
                        );
                    } else {
                        assert_eq!(
                            got,
                            Some(want),
                            "{rendition:?}: row {r} col {c} differs from the approved art"
                        );
                    }
                }
            }
        }
    }

    /// Every inked `irc` cell resolves to a token: an unrecognised index would leave a cell to draw
    /// in the default foreground and quietly lose its role.
    #[test]
    fn every_irc_primary_cell_has_a_role() {
        for row in irc_rows(Rendition::Primary) {
            for cell in row.iter().flatten() {
                assert!(cell.token.is_some(), "unmapped glyph {:?}", cell.glyph);
            }
        }
    }

    /// The wordmark carries the approved acid ramp BY ROW: row 0 is the bright top, the last row the
    /// deep green tail. #809 replaced per-cell brush shading with this four-rung ramp, so the test
    /// pins the ramp itself rather than the old shadow/body/crown roles.
    #[test]
    fn the_irc_art_carries_its_approved_row_ramp() {
        let rows = irc_rows(Rendition::Primary);
        assert_eq!(rows.len(), IRC_ART_HEIGHT);
        // The colour is per row, so any inked cell in a row names that row's rung.
        let row_index = |i: usize| -> u8 {
            rows[i]
                .iter()
                .flatten()
                .find_map(|c| c.index)
                .unwrap_or_else(|| panic!("row {i} has no inked cell"))
        };
        let ramp: Vec<u8> = (0..IRC_ART_HEIGHT).map(row_index).collect();
        assert_eq!(ramp, vec![226, 154, 82, 40], "the ramp is the approved one");
        // And a row is one colour throughout, not a mix.
        for (i, row) in rows.iter().enumerate() {
            let mut seen: Vec<u8> = row.iter().flatten().filter_map(|c| c.index).collect();
            let first = *seen.first().unwrap();
            seen.sort_unstable();
            seen.dedup();
            assert_eq!(seen, vec![first], "row {i} mixes colours: {seen:?}");
        }
    }

    /// The mono rendition spells the same glyphs and carries no colour at all — the braille is the
    /// picture, so a mono frame loses the ramp and nothing else.
    #[test]
    fn the_irc_mono_rendition_keeps_the_shape_and_drops_the_ramp() {
        let mono = irc_rows(Rendition::Mono);
        assert!(mono.iter().flatten().flatten().all(|c| c.index.is_none()));
        let prim = irc_rows(Rendition::Primary);
        for (i, (a, b)) in prim.iter().zip(&mono).enumerate() {
            let ga: Vec<char> = a.iter().map(|c| c.map_or(' ', |c| c.glyph)).collect();
            let gb: Vec<char> = b.iter().map(|c| c.map_or(' ', |c| c.glyph)).collect();
            assert_eq!(ga, gb, "row {i} lost its shape in mono");
        }
    }

    #[test]
    fn every_rendition_has_the_same_shape() {
        let a = rows(Rendition::Primary);
        let b = rows(Rendition::Fallback16);
        let c = rows(Rendition::Mono);
        assert_eq!(a.len(), ART_HEIGHT, "the art is {ART_HEIGHT} rows");
        assert_eq!(a.len(), b.len(), "the 16-colour fallback keeps the height");
        assert_eq!(a.len(), c.len(), "the mono fallback keeps the height");
        for (i, (ra, rb)) in a.iter().zip(&b).enumerate() {
            assert_eq!(
                ra.len(),
                rb.len(),
                "row {i} width differs between renditions"
            );
        }
    }

    /// The fallbacks spell the SAME wordmark: identical glyphs cell for cell. Only the escapes may
    /// differ, so a shape change can never land in one rendition and miss another.
    #[test]
    fn the_fallbacks_spell_the_same_letters() {
        let a = rows(Rendition::Primary);
        for other in [rows(Rendition::Fallback16), rows(Rendition::Mono)] {
            for (i, (ra, ro)) in a.iter().zip(&other).enumerate() {
                let ga: Vec<char> = ra.iter().map(|c| c.map_or(' ', |c| c.glyph)).collect();
                let go: Vec<char> = ro.iter().map(|c| c.map_or(' ', |c| c.glyph)).collect();
                assert_eq!(ga, go, "row {i} differs in glyphs");
            }
        }
    }

    /// The art is exactly the advertised width, and no row is wider — a row past the frame would be
    /// clipped mid-glyph and the mark would look broken.
    #[test]
    fn the_art_is_its_advertised_width() {
        let parsed = rows(Rendition::Primary);
        assert!(
            parsed.iter().any(|r| r.len() == ART_WIDTH),
            "no row reaches {ART_WIDTH}"
        );
        assert!(
            parsed.iter().all(|r| r.len() <= ART_WIDTH),
            "a row exceeds {ART_WIDTH}"
        );
    }

    /// Every inked cell resolves to a token on the colour renditions: an unrecognised index would
    /// leave a cell to draw in the default foreground and quietly lose its role.
    #[test]
    fn every_primary_cell_has_a_role() {
        for row in rows(Rendition::Primary) {
            for cell in row.iter().flatten() {
                assert!(cell.token.is_some(), "unmapped glyph {:?}", cell.glyph);
            }
        }
    }

    /// #809: the primary rendition keeps the art's OWN 256-colour indices, so it draws the approved
    /// palette instead of re-mapping indices onto theme roles (the tan/muted-green defect).
    #[test]
    fn the_irc_primary_cells_carry_their_literal_indices() {
        let mut seen = std::collections::HashSet::new();
        for row in irc_rows(Rendition::Primary) {
            for cell in row.iter().flatten() {
                if let Some(index) = cell.index {
                    seen.insert(index);
                }
            }
        }
        // The acid ramp the operator approved, one rung per row, as `wordmark.ans` stores it.
        for want in [226u8, 154, 82, 40] {
            assert!(seen.contains(&want), "index {want} never reached a cell");
        }
    }

    /// #809: the 16-colour and mono fallbacks have no 256-palette index to be literal about, so they
    /// keep resolving a theme token — `Color::Indexed(10)` would otherwise be misread as a palette
    /// slot.
    #[test]
    fn the_fallbacks_carry_no_literal_index() {
        for rendition in [Rendition::Fallback16, Rendition::Mono] {
            for row in irc_rows(rendition) {
                for cell in row.iter().flatten() {
                    assert!(cell.index.is_none(), "a fallback carried an index");
                }
            }
        }
    }

    /// #809: the animation only ever addresses cells INSIDE the art grid, and a bubble stays in the
    /// strip beside it. That is what keeps the picture from being re-lettered by its own animation:
    /// the overlay carries colours and glyph-free sweep marks, never replacement art.
    #[test]
    fn the_overlay_only_lights_cells_inside_the_art_and_bubbles_stay_beside_it() {
        for frame in 0..90u32 {
            let over = overlay(frame);
            for (col, row, colour) in &over.swept {
                assert!(
                    *row < IRC_ART_HEIGHT && *col < IRC_ART_WIDTH,
                    "swept out of grid"
                );
                assert_eq!(*colour, SWEEP_COLOUR);
            }
            for (col, row, _, _) in &over.bubbles {
                assert!(*row < IRC_ART_HEIGHT, "bubble rose past the art");
                assert!(
                    (IRC_ART_WIDTH..IRC_ART_WIDTH + BUBBLE_COLUMNS).contains(col),
                    "bubble at {col} left the strip"
                );
            }
        }
    }

    /// #809: the animation is never still for a whole cycle — a frame that lit nothing would read
    /// as the animation having stopped while the session is still loading.
    #[test]
    fn every_frame_of_a_cycle_animates() {
        for frame in 0..SWEEP_PERIOD {
            let over = overlay(frame);
            assert!(
                !over.swept.is_empty() || !over.bubbles.is_empty(),
                "frame {frame} was still"
            );
        }
    }

    /// #809: the sweep crosses the word — the lit column range MOVES as the counter advances, which
    /// is the effect itself rather than a band parked on one spot.
    #[test]
    fn the_sweep_band_travels_across_the_word() {
        let first: Vec<usize> = overlay(0).swept.iter().map(|(c, _, _)| *c).collect();
        let mid_at = SWEEP_PERIOD / 2;
        let mid: Vec<usize> = overlay(mid_at).swept.iter().map(|(c, _, _)| *c).collect();
        assert_ne!(first, mid, "the band did not move");
        // Over a full cycle it reaches both ends of the word.
        let all: Vec<usize> = (0..SWEEP_PERIOD)
            .flat_map(|f| overlay(f).swept.into_iter().map(|(c, _, _)| c))
            .collect();
        assert!(all.contains(&0) && all.contains(&(IRC_ART_WIDTH - 1)));
    }

    /// #809: `ui.splash` names, and the unknown-name refusal that keeps a typo visible.
    #[test]
    fn splash_modes_parse() {
        assert_eq!(SplashMode::from_name("full"), Some(SplashMode::Full));
        assert_eq!(
            SplashMode::from_name(" Compact "),
            Some(SplashMode::Compact)
        );
        assert_eq!(SplashMode::from_name("OFF"), Some(SplashMode::Off));
        assert_eq!(SplashMode::from_name("fancy"), None);
    }

    /// The progressive feature survives being a picture: a lit edge, a shaded edge, a cast shadow
    /// and at least one accent all reach the primary grid.
    #[test]
    fn the_art_carries_its_shading_and_accent() {
        let tokens: Vec<Token> = rows(Rendition::Primary)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|c| c.token)
            .collect();
        for want in [
            Token::StatusText,
            Token::SpeakerJackDim,
            Token::Rule,
            Token::Success,
        ] {
            assert!(tokens.contains(&want), "the art never uses {want:?}");
        }
    }

    /// The mono rendition has no colour but must still separate a lit edge from a cast shadow.
    #[test]
    fn the_mono_rendition_keeps_its_contrast() {
        let cells: Vec<Cell> = rows(Rendition::Mono)
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        assert!(cells.iter().any(|c| c.attr.bold), "nothing is bold");
        assert!(cells.iter().any(|c| c.attr.dim), "nothing is dim");
    }
}
