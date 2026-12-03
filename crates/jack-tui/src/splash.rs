//! The startup splash (#773): the committed ANSI artwork, parsed into renderable rows.
//!
//! ## Why the art is a data asset
//!
//! The mark used to be a `&'static str` array inside the renderer, so its shading, palette and
//! letterforms were welded to Rust syntax and could only be edited by hand — and a hand-edited
//! rendition could silently disagree with the other two. The art here is a committed `.ans` file
//! produced by a generator script that also ships beside it (`assets/banner-jack.gen.sh`), which is
//! the documented, reproducible source: `--check` re-renders and fails on any difference. The
//! provenance note travels in each file's own header, so the citation cannot be separated from the
//! art it describes.
//!
//! ## The three renditions
//!
//! `banner-jack.ans` is the 256-colour primary, `banner-jack.16.ans` its 16-colour fallback and
//! `banner-jack.mono.ans` a no-colour fallback. All three share one grid — a fallback that spelled
//! the wordmark differently would be a different logo — so the choice is a *rendition* pick, never
//! a *shape* pick. [`Rendition::from_env`] makes that choice once, at the launch seam, from the
//! same terminal facts the theme already honours.
//!
//! ## Legend
//!
//! Each non-space glyph is one legend letter, and the letter names a [`Token`] the caller's theme
//! resolves, so no colour literal reaches this module. `s`/`f` (stem/body) share one glyph and one
//! token; `l` (lit edge) and `x` (cast shadow) are distinct glyphs precisely so the mono rendition,
//! which has no colour at all, still reads. Token resolution therefore goes by the *colour index*
//! in the rendition's own escapes, which is also what proves the palette: a cell's meaning and its
//! hue are the same fact.

use crate::theme::Token;

/// The 256-colour primary rendition — the committed art.
const PRIMARY: &str = include_str!("../assets/banner-jack.ans");
/// The 16-colour ANSI fallback.
const FALLBACK16: &str = include_str!("../assets/banner-jack.16.ans");
/// The mono fallback, attributes only.
const MONO: &str = include_str!("../assets/banner-jack.mono.ans");

/// The mark's width in cells as drawn. A frame narrower than this clips it rather than reflowing:
/// the art is a picture, and a reflowed picture is a different picture.
pub const ART_WIDTH: usize = 76;

/// A row narrower than this gets the one-row compact mark instead of the art, which at that size
/// would be unreadable. The boundary is INCLUSIVE — see the renderer's own note on the `<=` slip.
pub const ART_MIN_WIDTH: u16 = 46;

/// How many rows the art occupies.
pub const ART_HEIGHT: usize = 9;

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

    /// The rendition's committed text.
    fn text(self) -> &'static str {
        match self {
            Rendition::Primary => PRIMARY,
            Rendition::Fallback16 => FALLBACK16,
            Rendition::Mono => MONO,
        }
    }
}

/// The token a 256-colour legend index names. `s` and `f` share `SpeakerJack`; the two edge roles
/// stay distinct from the shadow so a mono frame keeps its lit/shaded/cast separation.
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

/// The token a 16-colour legend index names — the same roles, collapsed onto the ANSI base set.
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

/// The mono rendition's attribute for a drawn glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Attr {
    /// Bold — the lit edge and every accent.
    pub bold: bool,
    /// Dim — the shaded edge, the texture and the cast shadow.
    pub dim: bool,
}

/// Keyed on the GLYPH, not on the legend letter: [`parse`] has already resolved a cell to the
/// character it will draw, so matching `l`/`d`/`s` here would never fire — those letters live only
/// in the generator, never in a `.ans`. The table mirrors `GLYPH` in `assets/banner-jack.gen.sh`,
/// where each role picks its character, so a glyph that changes there must change here.
fn attr_for(glyph: char) -> Attr {
    match glyph {
        // Lit edge and the three accent motifs: lit shapes read brighter than the body.
        '\u{2591}' | '\u{2584}' | '\u{2580}' | '\u{258c}' => Attr {
            bold: true,
            dim: false,
        },
        // Shaded edge, dither texture and the colon cast shadow.
        '\u{2593}' | '\u{2592}' | ':' => Attr {
            bold: false,
            dim: true,
        },
        _ => Attr::default(),
    }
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

/// Parse a rendition into rows of cells. Header lines (`;;`) are skipped; a blank row is kept as an
/// empty row so the art keeps its vertical rhythm. A space is a transparent cell.
fn parse(text: &'static str, sixteen: bool) -> Vec<Vec<Option<Cell>>> {
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.starts_with(";;") {
            continue;
        }
        let mut row = Vec::new();
        let mut token = None;
        let mut it = line.chars().peekable();
        while let Some(c) = it.next() {
            if c == '\u{1b}' {
                // `\u{1b}[38;5;NNNm` or `\u{1b}[0m`.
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
                } else if let Some(rest) = body.strip_suffix('m') {
                    let n = rest.rsplit(';').next().and_then(|v| v.parse::<u8>().ok());
                    token = n.and_then(|n| {
                        if sixteen {
                            token_for_index16(n)
                        } else {
                            token_for_index(n)
                        }
                    });
                }
                continue;
            }
            if c == ' ' {
                row.push(None);
            } else {
                row.push(Some(Cell {
                    glyph: c,
                    token,
                    attr: attr_for(c),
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

/// The parsed art for `rendition`, at most `width` cells wide.
#[must_use]
pub fn rows(rendition: Rendition) -> Vec<Vec<Option<Cell>>> {
    let sixteen = rendition == Rendition::Fallback16;
    let text = rendition.text();
    let mut parsed = parse(text, sixteen);
    parsed.truncate(ART_HEIGHT);
    parsed
}

/// The compact one-row mark for a frame too narrow for the art.
pub const COMPACT: &str = " \u{2591} JACK \u{2591}";

#[cfg(test)]
mod tests {
    use super::*;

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
