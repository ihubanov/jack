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
//! with the operator-approved v3 brush-script `jack` (#773, `toxic.*`). They are separate families
//! because they are separate pictures at different sizes — the default mark is 9 rows, the `irc` art
//! is 28 — so folding them into one grid would change a pinned default frame for no reason. #773 was
//! reopened because the second splash was invented rather than the approved one; the `toxic.*` files
//! are that approved art (seed 2026) embedded verbatim, and this module never re-letters them.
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
//! Token resolution goes by the *colour index* in each rendition's escapes, so a cell's meaning and
//! its hue are the same fact. The mono renditions carry attributes (`ESC[2m` dim, `ESC[1m` bold)
//! instead of colour, which is parsed here too so a mono frame keeps its lit/shaded separation.

use crate::theme::Token;

/// The default theme's 256-colour primary rendition.
const PRIMARY: &str = include_str!("../assets/banner-jack.ans");
/// The default theme's 16-colour ANSI fallback.
const FALLBACK16: &str = include_str!("../assets/banner-jack.16.ans");
/// The default theme's mono fallback, attributes only.
const MONO: &str = include_str!("../assets/banner-jack.mono.ans");

/// The `irc` theme's 256-colour primary rendition — the approved #773 art.
const IRC_PRIMARY: &str = include_str!("../assets/toxic.ans");
/// The `irc` theme's 16-colour ANSI fallback.
const IRC_FALLBACK16: &str = include_str!("../assets/toxic.16.ans");
/// The `irc` theme's mono fallback, attributes only.
const IRC_MONO: &str = include_str!("../assets/toxic.mono.ans");

/// The default mark's width in cells as drawn. A frame narrower than this clips it rather than
/// reflowing: the art is a picture, and a reflowed picture is a different picture.
pub const ART_WIDTH: usize = 76;

/// A row narrower than this gets the one-row compact mark instead of the default art, which at that
/// size would be unreadable. The boundary is INCLUSIVE — see the renderer's own note on the `<=` slip.
pub const ART_MIN_WIDTH: u16 = 46;

/// How many rows the default art occupies.
pub const ART_HEIGHT: usize = 9;

/// The `irc` art's width in cells as drawn.
pub const IRC_ART_WIDTH: usize = 74;

/// A row narrower than this gets the `irc` compact mark instead of the art. Between here and
/// [`IRC_ART_WIDTH`] the picture is clipped.
pub const IRC_ART_MIN_WIDTH: u16 = 60;

/// How many rows the `irc` art occupies — the blank top spacer plus the wordmark's 27 ink rows.
pub const IRC_ART_HEIGHT: usize = 28;

/// Chrome rows (header, rules, composer, status) an `irc` frame must still have room for on top of
/// the art. Below `IRC_ART_HEIGHT + this` the splash falls back to the compact mark: 28 rows of
/// picture on a 30-row terminal would leave the conversation a single row.
pub const IRC_ART_CHROME: u16 = 8;

/// Blank columns between the `irc` art's right edge and the info column.
pub const INFO_GAP: u16 = 2;

/// Columns reserved to the right of the `irc` art for the `-!-` info column when the frame is wide
/// enough to put it BESIDE the art (#773 note 3). Below `IRC_ART_WIDTH + INFO_GAP + this` the info
/// falls back to below the art, which costs rows but never crowds the picture. The column then takes
/// whatever the frame leaves past the indent, so this is a reservation and not a fixed width.
pub const INFO_COLUMN: u16 = 40;

/// The narrowest frame that still fits the art and an info column side by side.
pub const SIDE_BY_SIDE_MIN_WIDTH: u16 = IRC_ART_WIDTH as u16 + INFO_GAP + INFO_COLUMN;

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

/// One drawn cell: the glyph, the token its escape named, and the mono attribute.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
    /// The glyph to draw.
    pub glyph: char,
    /// The role the rendition's colour index named; `None` on an unrecognised index.
    pub token: Option<Token>,
    /// The mono attribute, always populated so the mono rendition needs no second pass.
    pub attr: Attr,
}

/// Which family's palette an escape index is read against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    /// The default shadow wordmark.
    Default,
    /// The `irc` toxic brush-script art.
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

    /// The `irc` art carries the acid palette: shadow, body and at least three distinct colour
    /// roles, which is what the PTY gate checks on the drawn frame.
    #[test]
    fn the_irc_art_carries_its_shading_and_accent() {
        let tokens: Vec<Token> = irc_rows(Rendition::Primary)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|c| c.token)
            .collect();
        for want in [Token::Rule, Token::SpeakerJack, Token::Success] {
            assert!(tokens.contains(&want), "the art never uses {want:?}");
        }
        let distinct: std::collections::HashSet<Token> = tokens.iter().copied().collect();
        assert!(
            distinct.len() >= 3,
            "only {} distinct colour roles",
            distinct.len()
        );
    }

    /// The `irc` mono rendition has no colour but must still separate a lit crown from the shadow.
    #[test]
    fn the_irc_mono_rendition_keeps_its_contrast() {
        let cells: Vec<Cell> = irc_rows(Rendition::Mono)
            .into_iter()
            .flatten()
            .flatten()
            .collect();
        assert!(cells.iter().any(|c| c.attr.bold), "nothing is bold");
        assert!(cells.iter().any(|c| c.attr.dim), "nothing is dim");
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
