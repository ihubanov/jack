//! File-path completion for the suggestion dropdown (#213, T-54).
//!
//! **Scope:** the FILE-PATHS source of the unified suggestion engine
//! (`docs/TUI_ARCHITECTURE_SPEC.md` §12) — triggered by an `@`-prefixed or path-like trailing
//! token. Slash commands are the other source (`crate::slash_menu`); the dropdown merges them in
//! `TuiUi::refresh_slash_menu`.
//!
//! **Operator-specified, not observed** (`docs/TUI_ARCHITECTURE_SPEC.md` §12).

use std::path::Path;

/// The trailing whitespace-delimited token of `input`, if it is **path-like**: it starts with `@`,
/// or it has a `/` that is not merely a **leading** one (so a lone `/word` stays a **slash
/// command**, while `/etc/host`, `./x`, `~/x` and `dir/x` are paths). `None` means the caret token
/// is a slash command or ordinary prose, so the file source contributes nothing.
#[must_use]
pub fn path_token(input: &str) -> Option<&str> {
    let tok = input
        .rsplit_once(char::is_whitespace)
        .map_or(input, |(_, t)| t);
    if tok.is_empty() {
        return None;
    }
    let bare = tok.strip_prefix('@').unwrap_or(tok);
    let path_like = tok.starts_with('@') || bare.rfind('/').is_some_and(|i| i > 0);
    path_like.then_some(tok)
}

/// Cap on how many entries a single listing offers, so completing in a huge directory stays cheap
/// and the dropdown stays readable.
const MAX_ENTRIES: usize = 64;

/// Directory entries completing `input`'s trailing path token under `cwd`, as **replacement
/// strings** ready for the composer — an `@` prefix and the directory part are preserved, and a
/// **directory entry carries a trailing `/`** so `Tab` can tell it completes a directory prefix
/// (§12). Returns empty when the token is not path-like or the directory cannot be read.
#[must_use]
pub fn path_matches(input: &str, cwd: &Path) -> Vec<String> {
    let Some(token) = path_token(input) else {
        return Vec::new();
    };
    let (prefix, dir, frag) = split_token(token);
    let base = if dir.is_empty() {
        cwd.to_path_buf()
    } else {
        cwd.join(&dir)
    };
    let Ok(rd) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Hide dotfiles unless the fragment itself asks for them (so `@.` completes `.gitignore`).
        if name.starts_with('.') && !frag.starts_with('.') {
            continue;
        }
        if !name.starts_with(&frag) {
            continue;
        }
        let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
        let mut s = String::with_capacity(prefix.len() + name.len() + 1);
        s.push_str(&prefix);
        s.push_str(&name);
        if is_dir {
            s.push('/');
        }
        out.push(s);
    }
    // Directories first, then case-insensitive by name.
    out.sort_by(|a, b| {
        b.ends_with('/')
            .cmp(&a.ends_with('/'))
            .then_with(|| a.to_lowercase().cmp(&b.to_lowercase()))
    });
    out.truncate(MAX_ENTRIES);
    out
}

/// Split a path token into `(prefix, dir, fragment)`: `prefix` is the leading `@` plus the
/// directory part including its trailing `/` (kept verbatim in the replacement); `dir` is the
/// directory to list (relative to `cwd`, or absolute); `fragment` is the partial name to complete.
fn split_token(token: &str) -> (String, String, String) {
    let (at, rest) = match token.strip_prefix('@') {
        Some(r) => ("@", r),
        None => ("", token),
    };
    match rest.rfind('/') {
        Some(i) => (
            format!("{at}{}", &rest[..=i]),
            rest[..i].to_string(),
            rest[i + 1..].to_string(),
        ),
        None => (at.to_string(), String::new(), rest.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_path_like_tokens_trigger_the_source() {
        // A bare `/word` is a SLASH COMMAND, not a path — the leading slash alone is not path-like.
        assert_eq!(path_token("/help"), None);
        assert_eq!(path_token("hello"), None);
        assert_eq!(path_token(""), None);
        // An `@`-token, a relative path, an absolute path (a second slash), `.`/`~` triggers.
        assert_eq!(path_token("see @src"), Some("@src"));
        assert_eq!(path_token("see src/x"), Some("src/x"));
        assert_eq!(path_token("open /etc/ho"), Some("/etc/ho"));
        assert_eq!(path_token("./x"), Some("./x"));
        assert_eq!(path_token("~/x"), Some("~/x"));
        // The token is the TRAILING one only.
        assert_eq!(path_token("@a b/c"), Some("b/c"));
    }

    #[test]
    fn entries_complete_the_fragment_and_dirs_get_a_slash() {
        let dir = std::env::temp_dir().join(format!("jack-pc-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("static")).unwrap();
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("start.txt"), "x").unwrap();
        fs::write(dir.join("other.md"), "x").unwrap();
        fs::write(dir.join(".hidden"), "x").unwrap();

        // `@st` → the dir `static/` first (dirs sort ahead), then `start.txt`; `scripts`,
        // `other.md` and the dotfile are excluded (they do not start with the fragment `st`).
        let ms = path_matches("look at @st", &dir);
        assert_eq!(ms, vec!["@static/".to_string(), "@start.txt".to_string()]);

        // A dotfile is only offered when the fragment itself starts with a dot.
        assert_eq!(path_matches("@.h", &dir), vec!["@.hidden".to_string()]);
        assert!(path_matches("@st", &dir)
            .iter()
            .all(|m| !m.contains("hidden")));

        // Listing INSIDE a directory keeps the `@dir/` prefix (and adds the entries within).
        let inside = path_matches("@scripts/", &dir);
        assert!(inside.is_empty(), "scripts is empty");

        // A non-path token contributes nothing.
        assert!(path_matches("hello", &dir).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
