//! Tab-completion for slash commands (#213, T-52/T-53/T-55).
//!
//! **Scope:** slash commands only — file paths and `@` are later (T-54). The list is the REAL one:
//! a menu can never offer a command Jack does not serve, or it re-creates the fabrication T-51
//! closed (a suggestion that does nothing).
//!
//! **Operator-specified, not observed** (`docs/TUI_ARCHITECTURE_SPEC.md` §12).

/// The commands Jack serves, in menu order. Keep in step with the interception in `run_interactive`
/// and with `turn.rs`'s reported `slash_commands`.
pub const COMMANDS: &[&str] = &["/help", "/effort", "/quit"];

/// Commands fuzzy-matching `input` — `input` starts with `/`, and its non-`/` part is a
/// **subsequence** of the command's non-`/` part (so `/q` → `/quit`, `/ef` → `/effort`). A lone `/`
/// matches every command. Shorter (better) matches first, then alphabetical, so the order is stable.
#[must_use]
pub fn matches(input: &str) -> Vec<&'static str> {
    let Some(rest) = input.strip_prefix('/') else {
        return Vec::new();
    };
    let needle: Vec<char> = rest.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut out: Vec<&'static str> = COMMANDS
        .iter()
        .copied()
        .filter(|cmd| is_subsequence(&needle, cmd))
        .collect();
    out.sort_by_key(|c| (c.len(), *c));
    out
}

/// `needle` is a subsequence of `cmd` (case-insensitive, ignoring the command's leading `/`).
fn is_subsequence(needle: &[char], cmd: &str) -> bool {
    let hay: Vec<char> = cmd
        .trim_start_matches('/')
        .chars()
        .flat_map(|c| c.to_lowercase())
        .collect();
    let mut it = hay.into_iter();
    needle.iter().all(|n| it.any(|h| h == *n))
}

/// The longest unambiguous completion of `input` against the real command list, if Tab should
/// change it: the sole match, or the longest common prefix of several — but only when that prefix
/// is longer than `input` (otherwise Tab would do nothing and should be a no-op). `None` means
/// "leave the composer alone".
#[must_use]
pub fn complete(input: &str) -> Option<String> {
    let ms = matches(input);
    match ms.as_slice() {
        [] => None,
        [only] => Some((*only).to_string()),
        many => {
            let lcp = longest_common_prefix(many)?;
            (lcp.len() > input.len()).then_some(lcp)
        }
    }
}

/// The longest common prefix of `ms` (byte-wise, ASCII command names), or `None` if fewer than two
/// or the prefix is empty.
#[must_use]
pub fn longest_common_prefix(ms: &[&str]) -> Option<String> {
    let first = ms.first()?;
    let mut end = first.len();
    for other in &ms[1..] {
        end = end.min(other.len());
        while end > 0 && first[..end] != other[..end] {
            end -= 1;
        }
    }
    (end > 0).then(|| first[..end].to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn q_tab_resolves_to_quit() {
        assert_eq!(matches("/q"), vec!["/quit"]);
        assert_eq!(complete("/q").as_deref(), Some("/quit"));
    }

    #[test]
    fn a_lone_slash_offers_everything_and_tab_extends_the_common_prefix() {
        assert_eq!(matches("/").len(), COMMANDS.len());
        assert_eq!(complete("/").as_deref(), Some("/"));
        // `/` completes to `/` (no change) — a no-op, so `None` is also acceptable; pin the rule:
        assert_eq!(complete("/"), longest_common_prefix(COMMANDS));
    }

    #[test]
    fn ambiguous_input_completes_to_the_common_prefix() {
        // `/` + 'e' matches /effort only among the three.
        assert_eq!(complete("/e").as_deref(), Some("/effort"));
    }

    #[test]
    fn a_non_slash_is_not_a_command() {
        assert!(matches("hello").is_empty());
        assert_eq!(complete("hello"), None);
    }

    #[test]
    fn no_match_is_a_noop() {
        assert!(matches("/zzz").is_empty());
        assert_eq!(complete("/zzz"), None);
    }
}
