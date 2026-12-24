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
        out.insert(key.to_string(), value);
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
                if let Some((_, escaped)) = chars.next() {
                    value.push(match escaped {
                        'n' => '\n',
                        't' => '\t',
                        other => other,
                    });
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
