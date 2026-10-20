//! A minimal, dependency-free syntax highlighter for **fenced code blocks** (**T-30**, spec §6.2).
//!
//! ## What this is
//!
//! T-30 (register: `docs/tui-implementation-plan.md`): *"Fenced code blocks syntax-highlighted
//! against the active theme."* Before this module a fenced body was a single `Color::Yellow` span
//! per line (`tui.rs`). Here a line is split into a small number of [`Kind`] runs — comments,
//! strings, keywords, numbers — and the caller maps each run to a [`crate::theme::Token`]. The
//! **hue** stays in the theme (T-02): this module names no colour.
//!
//! ## Deliberately small
//!
//! This is a line lexer, not a parser. It recognises, per line:
//!
//! * a line comment — `#` (python/shell/toml/…), `--` (sql/lua/…), else `//`;
//! * `/*` — treated as a comment to end of line (no multi-line state is kept);
//! * `"…"`, `'…'`, `` `…` `` string runs with `\` escapes;
//! * numeric runs (`0xFF`, `1.5`, `1_000`);
//! * identifiers that match the language's keyword set.
//!
//! Everything else is a `Default` run. **Non-coverage:** no multi-line block-comment nesting, no
//! raw-string forms, no contextual keywords, no per-language number/escape grammars. The kinds are
//! a highlight hint, never a correctness claim about the code.
//!
//! ## Why pure `std`
//!
//! Like [`crate::keymap`], this module names **no terminal type** — it compiles and unit-tests in
//! the default build (the `ratatui` stack is behind the off-by-default `tui` feature). The caller
//! ([`crate::tui`]) turns a [`Kind`] into a `Span` at the drawing edge.

/// The lexical class of a run of characters — a *hint* the caller maps to a theme token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Ordinary code: identifiers that are not keywords, punctuation, whitespace.
    Default,
    /// A comment (to end of line).
    Comment,
    /// A string literal (`"…"`, `'…'`, or a backtick run).
    String,
    /// A keyword for the fence's language.
    Keyword,
    /// A numeric literal.
    Number,
}

/// Split one line of `lang` (the fence info string, e.g. `rust` or `bash`) into [`Kind`] runs.
///
/// The runs are contiguous and, concatenated, reproduce `line` exactly — no character is dropped
/// or reordered (the invariant `tests::runs_cover_the_whole_line` guards). An unrecognised or empty
/// `lang` is still lexed (C-style `//` comments, no keywords), so a bare ``` fence is never left
/// un-highlighted by accident; the caller decides the plain fall-back.
#[must_use]
pub fn tokens<'a>(lang: &str, line: &'a str) -> Vec<(Kind, &'a str)> {
    let bytes = line.as_bytes();
    let n = bytes.len();
    let base = lang_base(lang);
    let comment = comment_start(&base);

    let mut out: Vec<(Kind, &'a str)> = Vec::new();
    let mut plain_start = 0usize;
    let mut i = 0usize;
    while i < n {
        let rest = &line[i..];
        // A comment runs to end of line — the only marker that can end the loop early.
        if comment.is_some_and(|c| rest.starts_with(c)) || rest.starts_with("/*") {
            push_plain(&mut out, line, plain_start, i);
            out.push((Kind::Comment, &line[i..]));
            return out;
        }
        let b = bytes[i];
        if b == b'"' || b == b'\'' || b == b'`' {
            let start = i;
            let mut j = i + 1;
            while j < n {
                if bytes[j] == b'\\' {
                    j += 2;
                    continue;
                }
                if bytes[j] == b {
                    j += 1;
                    break;
                }
                j += 1;
            }
            let end = floor_boundary(line, j.min(n));
            push_plain(&mut out, line, plain_start, start);
            out.push((Kind::String, &line[start..end]));
            i = end;
            plain_start = i;
            continue;
        }
        if b.is_ascii_digit() {
            let start = i;
            let mut j = i;
            while j < n && (is_ident_byte(bytes[j]) || bytes[j] == b'.') {
                j += 1;
            }
            push_plain(&mut out, line, plain_start, start);
            out.push((Kind::Number, &line[start..j]));
            i = j;
            plain_start = j;
            continue;
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            let mut j = i;
            while j < n && is_ident_byte(bytes[j]) {
                j += 1;
            }
            let word = &line[start..j];
            if is_keyword(&base, word) {
                push_plain(&mut out, line, plain_start, start);
                out.push((Kind::Keyword, word));
                plain_start = j;
            }
            // A non-keyword identifier stays inside the pending Default run.
            i = j;
            continue;
        }
        // Any other byte opens a Default run; step one whole UTF-8 char so a slice never splits one.
        i += utf8_len(b);
    }
    push_plain(&mut out, line, plain_start, n);
    out
}

/// Emit the pending `Default` run `[start, end)`, if it is non-empty.
fn push_plain<'a>(out: &mut Vec<(Kind, &'a str)>, line: &'a str, start: usize, end: usize) {
    if start < end {
        out.push((Kind::Default, &line[start..end]));
    }
}

/// The lower-cased language word from a fence info string — `"rust  "` / `"Rust"` → `"rust"`.
fn lang_base(lang: &str) -> String {
    lang.trim()
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// The line-comment marker for a language, or `None` if it has none we recognise. Unknown languages
/// default to the C-style `//` so a fence still gets *a* comment rule.
fn comment_start(base: &str) -> Option<&'static str> {
    if member(HASH_LANGS, base) {
        Some("#")
    } else if member(DASH_LANGS, base) {
        Some("--")
    } else {
        Some("//")
    }
}

/// Whether `base` is one of the space-separated names in `set`.
fn member(set: &str, base: &str) -> bool {
    set.split_whitespace().any(|name| name == base)
}

/// Whether `word` is a keyword in `base`'s language.
fn is_keyword(base: &str, word: &str) -> bool {
    member(keywords_str(base), word)
}

/// A language's keyword set as a space-separated string — a single unbreakable literal, so the
/// formatter never has to reflow a keyword list — or `""` for an unknown language (no keyword
/// colouring rather than a wrong one).
fn keywords_str(base: &str) -> &'static str {
    match base {
        "rust" | "rs" => RUST_KW,
        "python" | "py" => PYTHON_KW,
        "javascript" | "js" | "typescript" | "ts" | "json" => JS_KW,
        "bash" | "sh" | "shell" | "zsh" => SHELL_KW,
        _ => "",
    }
}

/// Step back to the nearest char boundary at or below `i`, so a byte-range slice is always valid.
fn floor_boundary(s: &str, mut i: usize) -> usize {
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Whether `b` can appear in an identifier or a numeric literal.
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The length in bytes of a UTF-8 sequence from its leading byte.
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >= 0xF0 {
        4
    } else if b >= 0xE0 {
        3
    } else {
        2
    }
}

const HASH_LANGS: &str = "python py bash sh shell zsh toml yaml yml ruby rb perl r";

const DASH_LANGS: &str = "sql lua haskell hs elm";

const RUST_KW: &str = "as async await break const continue crate dyn else enum extern false fn for if impl in let loop match mod move mut pub ref return self Self static struct super trait true type unsafe use where while";

const PYTHON_KW: &str = "and as assert async await break class continue def del elif else except False finally for from global if import in is lambda None not or pass raise return True try while with yield";

const JS_KW: &str = "async await break case catch class const continue default delete do else export extends false finally for from function if import in instanceof let new null of return static super switch this throw true try typeof undefined var void while yield";

const SHELL_KW: &str = "if then else elif fi for while do done case esac function in return export local readonly alias unset";

#[cfg(test)]
mod tests {
    use super::*;

    /// The fundamental invariant: the runs, concatenated, reproduce the input byte-for-byte.
    fn concat(lang: &str, line: &str) -> String {
        tokens(lang, line).into_iter().map(|(_, s)| s).collect()
    }

    #[test]
    fn runs_cover_the_whole_line() {
        let lines = [
            "let x = 1; // note",
            "    if a && b { \"s\\\"t\" }",
            "# python comment",
            "-- sql comment",
            "plain prose, no fence language",
            "let s = \"héllo wörld\";",
            "",
        ];
        for line in lines {
            for lang in ["rust", "python", "sql", "brainfuck", ""] {
                assert_eq!(concat(lang, line), line, "lang={lang} line={line:?}");
            }
        }
    }

    #[test]
    fn a_rust_keyword_is_tagged_and_a_number_too() {
        let ts = tokens("rust", "let x = 42;");
        assert!(ts.contains(&(Kind::Keyword, "let")), "{ts:?}");
        assert!(ts.contains(&(Kind::Number, "42")), "{ts:?}");
        assert!(ts.iter().any(|(k, _)| *k == Kind::Default), "{ts:?}");
    }

    #[test]
    fn a_hash_comment_runs_to_end_of_line() {
        let ts = tokens("python", "x = 1  # note");
        assert_eq!(ts.last(), Some(&(Kind::Comment, "# note")), "{ts:?}");
    }

    #[test]
    fn a_string_literal_is_one_run() {
        let ts = tokens("rust", "let s = \"hi\";");
        assert!(ts.contains(&(Kind::String, "\"hi\"")), "{ts:?}");
    }

    #[test]
    fn a_bare_identifier_is_a_single_default_run() {
        assert_eq!(tokens("rust", "hello"), vec![(Kind::Default, "hello")]);
    }

    #[test]
    fn an_unknown_language_still_lexes_c_style_comments() {
        let ts = tokens("brainfuck", "// x");
        assert_eq!(ts, vec![(Kind::Comment, "// x")]);
    }

    #[test]
    fn a_multibyte_char_does_not_split_a_slice() {
        // A backtick string containing a multibyte char must round-trip (no mid-char panic).
        let line = "echo `caf\u{e9}` done";
        assert_eq!(concat("bash", line), line);
    }
}
