//! YAML frontmatter for `SKILL.md` and agent files (#883).
//!
//! Frontmatter is a `---`-fenced YAML mapping. The loader used to read it with `split_once(':')`
//! line by line, which reported a block scalar as the literal `>-` and dropped its indented body —
//! so every skill written in the usual style (`description: >-` followed by indented prose) indexed
//! with no usable description and could never trigger by description (#883).
//!
//! This parses the mapping properly: block scalars (`>`, `>-`, `>+`, `|`, `|-`, `|+`), multi-line
//! plain and quoted scalars, and `#` comments. Every key is returned; the callers use the ones they
//! know, so an unknown key is ignored exactly as before.
//!
//! **Malformed frontmatter is reported, not fatal.** A block this parser cannot read comes back as
//! `Err(reason)` and the caller falls back to the old tolerant line reader: malformed/absent
//! frontmatter still loads the skill (spec §3), it just does not get the YAML reading. That is the
//! whole reason this returns a `Result` instead of quietly guessing — a fallback that is not
//! recorded would let a parse defect look like empty frontmatter.
//!
//! Deliberately **not** a general YAML parser. It covers the mapping-of-scalars shape frontmatter
//! actually uses and refuses (rather than mis-reads) everything else: a nested mapping or a flow
//! sequence (`tools: [a, b]`) is not this module's business, and `tools` is parsed by its own
//! caller-side function. What it must never do is turn text the model gave into a different string
//! without saying so.
//!
//! **Control sequences are stripped here (#879).** Every value goes through
//! [`strip_control_sequences`](super::strip_control_sequences) before it is returned, so no caller
//! can hand an ESC — and with it an OSC 52 that rewrites the operator's clipboard on DRAW — to a
//! terminal, whatever key it reads. Doing it once at the parse means the whole sequence and its
//! payload are consumed for every key (name, description, `argument-hint`, `when_to_use`) instead of
//! each consumer remembering; the callers' own strips stay only as a second layer. This is the one
//! deliberate exception to the sentence above, and it is the string the model did not type: a
//! control sequence in a cell is never wanted. Text with no sequence in it is byte-for-byte
//! unchanged.

use std::collections::HashMap;

/// A block scalar's indicator: how lines are joined, and how the trailing newlines are chomped.
struct Block {
    /// `>` folds newlines into spaces; `|` keeps them.
    folded: bool,
    /// `-` strips trailing newlines, `+` keeps them, `None` clips to one.
    chomp: Option<char>,
}

/// Read a frontmatter block (the lines BETWEEN the `---` fences) into its key/value pairs.
///
/// `Err` carries the reason, for the caller's debug note; the caller then uses its tolerant reader.
pub fn block(lines: &[&str]) -> Result<HashMap<String, String>, String> {
    let mut out = HashMap::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim_end();
        i += 1;
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        if indent_of(line) > 0 {
            // Nothing opened a continuation, so an indented line here has no home.
            return Err(format!("unexpected indented line {line:?}"));
        }
        let (key, rest) = line
            .split_once(':')
            .ok_or_else(|| format!("no `key:` separator in {line:?}"))?;
        let key = key.trim();
        if key.is_empty()
            || !key
                .chars()
                .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!("unusable key {key:?}"));
        }
        let rest = rest.trim();
        let value = if let Some(block) = block_indicator(rest) {
            let (value, consumed) = block_scalar(&lines[i..], block)?;
            i += consumed;
            value
        } else if let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') {
            let (value, consumed) = quoted_scalar(rest, quote, &lines[i..])?;
            i += consumed;
            value
        } else {
            let (value, consumed) = plain_scalar(rest, &lines[i..]);
            i += consumed;
            value
        };
        // #879: the value is cleaned HERE so every key a caller reads is already free of escape
        // sequences and their payload. A double-quoted `\e` has become a real ESC by now, which is
        // exactly why this is the seam and not each caller's own read.
        out.insert(key.to_string(), super::strip_control_sequences(&value));
    }
    Ok(out)
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// A `>`, `>-`, `>+`, `|`, `|-` or `|+` indicator, with any trailing comment stripped.
fn block_indicator(rest: &str) -> Option<Block> {
    let indicator = rest.split_whitespace().next()?;
    let folded = match indicator.chars().next()? {
        '>' => true,
        '|' => false,
        _ => return None,
    };
    // A comment may follow the indicator (`description: > # note`), but nothing else may.
    let tail = &indicator[1..];
    let chomp = match tail {
        "" => None,
        "-" => Some('-'),
        "+" => Some('+'),
        _ => return None,
    };
    Some(Block { folded, chomp })
}

/// A block scalar's indented body. Returns the joined text and how many lines it consumed.
///
/// The block's own indent is the first non-blank line's; lines shallower than that end it, so a
/// following top-level key is not swallowed. Blank lines are kept (they are meaningful in a literal
/// and become a newline in a folded one) but a trailing run of them only survives `+`.
fn block_scalar(lines: &[&str], block: Block) -> Result<(String, usize), String> {
    let indent = lines
        .iter()
        .find(|line| !line.trim().is_empty())
        .map(|line| indent_of(line))
        .unwrap_or(0);
    if indent == 0 {
        return Ok((String::new(), 0));
    }
    let mut value = String::new();
    let mut previous_blank = false;
    let mut consumed = 0;
    for line in lines {
        let line = line.trim_end();
        if line.trim().is_empty() {
            value.push('\n');
            previous_blank = true;
            consumed += 1;
            continue;
        }
        if indent_of(line) < indent {
            break;
        }
        let text = &line[indent..];
        if block.folded {
            // A newline between two ordinary lines is a space; a blank line stays a newline.
            if !value.is_empty() && !previous_blank {
                value.push(' ');
            }
        } else if !value.is_empty() {
            value.push('\n');
        }
        value.push_str(text);
        previous_blank = false;
        consumed += 1;
    }
    Ok((chomp(value, block.chomp), consumed))
}

/// Apply the chomp indicator: `-` nothing, `+` everything, default one newline.
fn chomp(mut value: String, chomp: Option<char>) -> String {
    match chomp {
        // Keep retains every trailing break. The loop already emitted one per trailing blank
        // line, and a trailing non-blank has emitted none — so this restores that line's own
        // break. Unconditional, because the already-present newlines are the blanks' own.
        Some('+') => {
            if !value.is_empty() {
                value.push('\n');
            }
            value
        }
        Some('-') => {
            while value.ends_with('\n') {
                value.pop();
            }
            value
        }
        _ => {
            while value.ends_with('\n') {
                value.pop();
            }
            if !value.is_empty() {
                value.push('\n');
            }
            value
        }
    }
}

/// A quoted scalar, which may span lines. Returns the unquoted text and lines consumed.
///
/// Double quotes honour backslash escapes (a `\"` does not close the scalar); single quotes are
/// literal, as in YAML — the doubled `''` escape is the only one, and it is un-doubled.
///
/// **#879**: `\e` and `\xNN` are decoded as well, because a frontmatter value is the ONE place an
/// escape sequence is usually written ESCAPED rather than as a raw byte (`description: "Ship
/// \e]52;c;…\x07"`). Decoding here is what puts a real ESC in front of the strip at the bottom of
/// [`block`]; anything unrecognised keeps the following character, as before.
fn quoted_scalar(rest: &str, quote: char, lines: &[&str]) -> Result<(String, usize), String> {
    let mut source: Vec<&str> = vec![&rest[quote.len_utf8()..]];
    source.extend(lines.iter().copied());
    let mut value = String::new();
    for (index, line) in source.iter().enumerate() {
        let line = if index == 0 {
            line.trim_end()
        } else {
            // YAML folds a line break inside a flow scalar into a space, and the continuation's
            // own indentation goes with it.
            let trimmed = line.trim_end().trim_start();
            value.push(' ');
            trimmed
        };
        let mut chars = line.char_indices();
        while let Some((at, c)) = chars.next() {
            if c == '\\' && quote == '"' {
                match chars.next() {
                    // `\xNN`: exactly two hex digits, else the `x` stands for itself.
                    Some((_, 'x')) => {
                        let digits: String = chars.clone().take(2).map(|(_, d)| d).collect();
                        // `from_str_radix` also rejects a short or non-hex pair, and pushes no
                        // `char::from(0)` for it — the matched `Ok` arm is what gates the pushes.
                        match u8::from_str_radix(&digits, 16) {
                            Ok(byte) if digits.len() == 2 => {
                                chars.next();
                                chars.next();
                                value.push(char::from(byte));
                            }
                            _ => value.push('x'),
                        }
                    }
                    Some((_, escaped)) => value.push(match escaped {
                        'n' => '\n',
                        't' => '\t',
                        'e' => '\u{1b}',
                        '0' => '\0',
                        'a' => '\u{07}',
                        other => other,
                    }),
                    None => {}
                }
                continue;
            }
            if c == quote {
                if quote == '\'' && line[at + 1..].starts_with('\'') {
                    value.push('\'');
                    chars.next();
                    continue;
                }
                // The scalar ends here; it began on the key's own line, so only the
                // continuation lines it spanned are consumed.
                return Ok((value, index));
            }
            value.push(c);
        }
    }
    Err(format!("unterminated {quote} quoted scalar"))
}

/// A plain (unquoted) scalar, including its indented continuation lines. Returns the text and
/// lines consumed.
///
/// A plain scalar ends at a blank line, a `#` comment, or a line at or left of the key's indent.
/// Continuation lines are joined with a single space, which is what YAML's folding does for the
/// wrapped single-line description this exists to rescue.
fn plain_scalar(rest: &str, lines: &[&str]) -> (String, usize) {
    let mut parts = vec![strip_comment(rest).trim().to_string()];
    let mut consumed = 0;
    for line in lines {
        let line = line.trim_end();
        if line.trim().is_empty() || indent_of(line) == 0 || line.trim_start().starts_with('#') {
            break;
        }
        parts.push(strip_comment(line.trim()).trim().to_string());
        consumed += 1;
    }
    (parts.join(" "), consumed)
}

/// Strip a trailing ` # comment`. A `#` only starts one at a word boundary, so `C#` survives.
fn strip_comment(value: &str) -> &str {
    let bytes = value.as_bytes();
    for (at, _) in value.match_indices('#') {
        if at > 0 && bytes[at - 1] == b' ' {
            return &value[..at];
        }
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_of(src: &str) -> Vec<&str> {
        src.lines().collect()
    }

    /// **#879** — the parse is the ONE seam every caller reads a key through, so an escape sequence
    /// and its payload are consumed here, for EVERY key, before any surface sees the value.
    ///
    /// Both values are DOUBLE-QUOTED scalars carrying `\e`/`\x07` escapes: those become real
    /// control bytes inside `quoted_scalar`, after the text has already been committed to a
    /// `String` — which is exactly why a strip left to each caller could miss them and this seam
    /// cannot. (An UNQUOTED scalar does not decode backslashes, so a literal `\e` there stays
    /// printable text; that is YAML's rule, not a gap.)
    #[test]
    fn a_quoted_scalar_carries_its_escapes_into_this_strip() {
        let map = block(&block_of(
            "name: \"de\\e]52;c;Y29weQ==\\x07mo\"\ndescription: \"Ships \\e[1mthe\\e[0m build\"\n",
        ))
        .unwrap();
        assert_eq!(
            map["name"], "demo",
            "the name's OSC and payload are consumed"
        );
        assert_eq!(
            map["description"], "Ships the build",
            "the CSI pair and its payload are consumed, the words kept"
        );
        assert!(
            !map["description"].contains('\u{1b}'),
            "no ESC leaves the parse"
        );
    }

    /// Every key is cleaned, not just the two the loaders happen to use — a caller that reads
    /// `argument-hint` or `when_to_use` gets a clean value with no code of its own.
    #[test]
    fn every_key_is_stripped_not_only_the_known_ones() {
        let map = block(&block_of(
            "name: x\nargument-hint: <file>\x1b]0;t\x07\nwhen_to_use: it \x1b[1mbold\x1b[0ms\n",
        ))
        .unwrap();
        assert_eq!(map["argument-hint"], "<file>");
        assert_eq!(map["when_to_use"], "it bolds");
    }

    /// A block scalar is stripped over its whole JOINED value (`\t`/`\n` survive the strip, which is
    /// the documented contract), and plain text with no sequence is untouched byte-for-byte.
    #[test]
    fn a_block_scalar_is_stripped_and_plain_text_is_unchanged() {
        let map = block(&block_of(
            "description: >\n  Ship \x1b[1mthe\x1b[0m build\n  now\nother: nothing here\n",
        ))
        .unwrap();
        assert_eq!(map["description"], "Ship the build now\n");
        assert_eq!(map["other"], "nothing here");
    }
}
