//! Cleaning an operand token into the path it names, before the guard matches it.
//!
//! Two forms make a token look unanchored when the path behind it is in fact named:
//!
//! * a `:line` or `:line:line` suffix, and the `:line:///` shape a docs match leaves behind
//!   (`asset_menu.rs:815:///`). The suffix is forgeable, so only the residue is ever matched.
//! * a loop variable (`$f`, `${f}`) whose `for` list is literal in the same command text. The
//!   variable carries no path of its own, so it is expanded to the words of its list and each
//!   expanded word is matched.
//!
//! Both helpers are pure text work: no filesystem access, no `Path::exists`.

/// The residue of `token` with a `:line` / `:line,line` / `:line-line` suffix and the `:///` run of
/// a docs match removed. A token with no such suffix comes back unchanged, and so does one that
/// carries nothing but a separator (`/` stays `/`, `:/` keeps one `:`).
pub fn strip_line_suffix(token: &str) -> &str {
    if has_scheme(token) {
        return token;
    }
    let mut out = token;
    loop {
        // The `/` run of `asset_menu.rs:815:///` and the separator `:` both go first, so the
        // `rsplit_once` below sees `asset_menu.rs:815` and `498:` sees a bare `498`.
        let trimmed = out.trim_end_matches(['/', ':']);
        if let Some((head, tail)) = trimmed.rsplit_once(':') {
            if !head.is_empty() && is_line_group(tail) {
                out = head;
                continue;
            }
        }
        if trimmed.is_empty() {
            // A separator-only token (`:/`, `:///`) keeps one `:`; a `/` run (`/`) stays whole.
            return if out.starts_with(':') { &out[..1] } else { out };
        }
        return trimmed;
    }
}

/// Whether `token` opens with a URL scheme, whose `:` belongs to the scheme and not a line number.
///
/// `http://h:8080/x` is a URL and is matched whole; `asset_menu.rs:815:///` is a file and a docs
/// match, because the text before its `://` is a file name, not a scheme.
fn has_scheme(token: &str) -> bool {
    let Some((head, _)) = token.split_once("://") else {
        return false;
    };
    let scheme = head.rsplit('/').next().unwrap_or_default();
    !scheme.is_empty()
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
        && scheme.chars().any(|c| c.is_ascii_alphabetic())
}

/// A single line number (`815`), a range (`12-14`) or a `sed` line pair (`12,14`).
fn is_line_group(tail: &str) -> bool {
    if tail.is_empty() {
        return false;
    }
    tail.split(['-', ','])
        .all(|part| !part.is_empty() && part.len() <= 9 && part.chars().all(|c| c.is_ascii_digit()))
}

/// One `for` loop with a literal word list, as written in `command`.
pub struct ForList {
    pub var: String,
    pub words: Vec<String>,
}

impl ForList {
    /// The words `token` stands for, or `None` when `token` does not use this variable.
    ///
    /// `$f` expands to every word of the list; `$f.md` expands to each word with `.md` appended.
    fn expand(&self, token: &str) -> Option<Vec<String>> {
        let rest = token
            .strip_prefix("${")
            .and_then(|r| r.strip_prefix(self.var.as_str()))
            .and_then(|r| r.strip_prefix('}'))
            .or_else(|| {
                token
                    .strip_prefix('$')
                    .and_then(|r| r.strip_prefix(self.var.as_str()))
            })?;
        if !rest.is_empty() && !rest.starts_with(['.', '/', '_', '-']) {
            return None; // `$fg` must not expand from `f`
        }
        Some(
            self.words
                .iter()
                .map(|w| format!("{w}{rest}"))
                .collect::<Vec<_>>(),
        )
    }
}

/// Every literal `for VAR in a b c` list in `command`.
pub fn for_lists(command: &str) -> Vec<ForList> {
    let words: Vec<&str> = command.split_whitespace().collect();
    let mut lists = Vec::new();
    for (i, word) in words.iter().enumerate() {
        let (var, mut at) = match word.strip_prefix("for ") {
            Some(var) => (var, i + 1),
            None if *word == "for" => (words.get(i + 1).copied().unwrap_or_default(), i + 2),
            None => continue,
        };
        if words.get(at).copied() != Some("in")
            || var.is_empty()
            || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            continue;
        }
        at += 1;
        let mut body = Vec::new();
        for w in words.get(at..).unwrap_or_default() {
            let w = w.trim_end_matches(';');
            if w == "do" || w.is_empty() {
                break;
            }
            body.push(strip_line_suffix(w).to_string());
        }
        // `for f in $@` names no literal word, so it expands to nothing usable.
        if body.is_empty() || body.iter().all(|w| w.starts_with('$')) {
            continue;
        }
        lists.push(ForList {
            var: var.to_string(),
            words: body,
        });
    }
    lists
}

/// What `token` names once its loop variable, if any, is expanded from `lists`.
///
/// Returns the token itself when no loop list claims it, so a caller can treat one shape.
pub fn expanded(token: &str, lists: &[ForList]) -> Vec<String> {
    for list in lists {
        if let Some(words) = list.expand(token) {
            return words;
        }
    }
    vec![token.to_string()]
}

/// `command` with every loop variable replaced by the words of its own literal list.
///
/// The line is rewritten rather than split so a caller that hands the whole line on — the
/// allowlist rule needs the full text — still sees the `for … do … done` frame and only the
/// variable uses become literal paths.
pub fn expand_lists(command: &str) -> String {
    let lists = for_lists(command);
    if lists.is_empty() {
        return command.to_string();
    }
    command
        .split_whitespace()
        .map(|word| {
            let core = word.trim_end_matches(';');
            let words = expanded(core, &lists);
            if words.len() == 1 && words[0] == core {
                return word.to_string();
            }
            let joined = words.join(" ");
            if word.ends_with(';') {
                format!("{joined};")
            } else {
                joined
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The directory an EXPLICIT leading `cd` anchors the command line to, and the line after it.
///
/// A relative operand of a `cd /tree && grep x file.rs` line is not resolved against the session's
/// cwd: the shell reads `/tree/file.rs`. This returns the `dir` the line opens with and the
/// `remainder` behind the `&&`, so a caller can resolve each relative operand against `dir` and
/// contain it there. Both halves are borrowed from `command`.
///
/// Only one shape is recognised, and deliberately: the command line must OPEN with `cd`, the line
/// must hold no SECOND `cd` (that relocates every operand after it, so anchoring the tail on the
/// prefix would point at the wrong directory), the separator must be a spaced `&&`, and the operand
/// must be a plain path. Everything else — `cd $VAR`, a subshell `(cd … && …)`, `cd;`, `cd&&` —
/// answers `None` and keeps the conservative workspace-join reading. The operand may be relative
/// or carry `..`; containment is the caller's question, not this one's, because only the caller can
/// resolve it.
pub fn cd_anchor(command: &str) -> Option<(&str, &str)> {
    if command
        .split_whitespace()
        .filter(|word| *word == "cd")
        .count()
        != 1
    {
        return None;
    }
    let rest = command.strip_prefix("cd")?;
    let rest = rest.strip_prefix(' ')?;
    let end = rest.find(' ')?;
    let (dir, after) = rest.split_at(end);
    if !is_plain_dir(dir) {
        return None;
    }
    let remainder = after
        .trim_start_matches(' ')
        .strip_prefix("&&")?
        .strip_prefix(' ')?;
    if remainder.is_empty() {
        return None;
    }
    Some((dir, remainder))
}

/// A path shaped only from `[A-Za-z0-9_./-]` (`/outside/w`, `../w`, `crates/x`). No `~`, `$`, glob
/// or quote, so the caller can resolve it without a shell.
fn is_plain_dir(dir: &str) -> bool {
    !dir.is_empty()
        && dir
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '/' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_explicit_leading_cd_anchors_the_remainder_to_its_directory() {
        assert_eq!(
            cd_anchor("cd /outside/w && grep -n x asset_menu.rs"),
            Some(("/outside/w", "grep -n x asset_menu.rs"))
        );
        assert_eq!(
            cd_anchor("cd ../w && cat file.rs"),
            Some(("../w", "cat file.rs"))
        );
    }

    #[test]
    fn a_second_cd_a_variable_or_another_separator_is_not_one_anchor() {
        // The second `cd` relocates what follows, so the prefix no longer describes the tail.
        assert_eq!(
            cd_anchor("cd /outside/w && cat a.rs && cd /elsewhere && cat b.rs"),
            None
        );
        // A subshell group anchors only its own contents.
        assert_eq!(cd_anchor("(cd /elsewhere && cat tui.rs)"), None);
        // A variable cannot be resolved without a shell, and the glued separators are not spaced.
        assert_eq!(cd_anchor("cd $TREE && cat tui.rs"), None);
        assert_eq!(cd_anchor("cd /w&& cat tui.rs"), None);
        assert_eq!(cd_anchor("grep -n x file.rs"), None);
        // A `cd` with nothing behind the `&&` anchors nothing.
        assert_eq!(cd_anchor("cd /w &&"), None);
    }

    #[test]
    fn a_line_suffix_comes_off_and_the_residue_is_the_path() {
        for (token, residue) in [
            ("asset_menu.rs:815", "asset_menu.rs"),
            ("asset_menu.rs:815:///", "asset_menu.rs"),
            ("notice.rs:211:///", "notice.rs"),
            ("tui.rs:961:///", "tui.rs"),
            ("498:///", "498"),
            ("504:///", "504"),
            (
                "crates/jack-cli/tests/tui_pty.rs:8690-8760",
                "crates/jack-cli/tests/tui_pty.rs",
            ),
            ("/etc/shadow:1", "/etc/shadow"),
        ] {
            assert_eq!(strip_line_suffix(token), residue, "{token}");
        }
    }

    #[test]
    fn a_token_with_no_line_suffix_is_untouched() {
        for token in [
            "crates/jack-tui/Cargo.toml",
            "$f",
            "nothere:notes",
            "origin/main",
            "/work/project",
            "a:b/c",
        ] {
            assert_eq!(strip_line_suffix(token), token);
        }
    }

    #[test]
    fn a_separator_only_token_keeps_a_separator() {
        assert_eq!(strip_line_suffix(":/"), ":");
        assert_eq!(strip_line_suffix(":///"), ":");
        assert_eq!(strip_line_suffix("498:"), "498");
        assert_eq!(strip_line_suffix("crates/a.rs:12,14"), "crates/a.rs");
    }

    #[test]
    fn a_url_keeps_its_port() {
        for url in [
            "http://h.example:8080/x/y",
            "https://192.168.1.4:8443",
            "file:///x/y",
        ] {
            assert_eq!(strip_line_suffix(url), url, "{url}");
        }
    }

    #[test]
    fn a_for_list_expands_its_variable_to_its_words() {
        let lists = for_lists("for f in 833.md 833-v2.md; do grep -n x $f; done");
        assert_eq!(expanded("$f", &lists), ["833.md", "833-v2.md"]);
        assert_eq!(expanded("${f}", &lists), ["833.md", "833-v2.md"]);
        assert_eq!(expanded("$f.bak", &lists), ["833.md.bak", "833-v2.md.bak"]);
    }

    #[test]
    fn a_for_list_only_claims_its_own_variable() {
        let lists = for_lists("for f in a.md b.md; do sed -n 1p $g $f $fg; done");
        assert_eq!(expanded("$g", &lists), ["$g"]);
        assert_eq!(expanded("$fg", &lists), ["$fg"]);
        assert_eq!(expanded("$f", &lists), ["a.md", "b.md"]);
    }

    #[test]
    fn a_for_list_needs_more_than_one_word_and_stops_at_do() {
        assert!(for_lists("for f in $@; do echo $f; done").is_empty());
        assert!(for_lists("for f in; do echo; done").is_empty());
        let lists = for_lists("for f in a.md b.md\ndo echo");
        assert_eq!(expanded("$f", &lists), ["a.md", "b.md"]);
    }

    #[test]
    fn a_list_word_carries_its_own_trailing_punctuation_free() {
        let lists = for_lists("for f in a.md; b.md; do");
        assert_eq!(expanded("$f", &lists), ["a.md", "b.md"]);
    }

    #[test]
    fn an_expanded_word_is_matched_as_its_residue() {
        // The guard refuses only when the residue is unmatched, so a list word that is itself a
        // docs hit must not drag its `:line` into the match.
        let lists = for_lists("for f in menu.rs:815:/// notice.rs:211:///; do cat $f; done");
        let words = expanded("$f", &lists);
        let residues: Vec<&str> = words.iter().map(|w| strip_line_suffix(w)).collect();
        assert_eq!(residues, ["menu.rs", "notice.rs"]);
    }
}
