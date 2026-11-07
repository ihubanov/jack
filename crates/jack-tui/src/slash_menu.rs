//! Tab-completion for slash commands (#213, T-52/T-53/T-55).
//!
//! **Scope:** slash commands only — file paths and `@` are later (T-54). The list is the REAL one:
//! a menu can never offer a command Jack does not serve, or it re-creates the fabrication T-51
//! closed (a suggestion that does nothing).
//!
//! **Operator-specified, not observed** (`docs/TUI_ARCHITECTURE_SPEC.md` §12).

/// The commands Jack serves, in menu order. Keep in step with the interception in `run_interactive`
/// and with `turn.rs`'s reported `slash_commands`.
///
/// `/model` (#507) is here because the interactive surface serves it: no argument opens the model
/// picker, `/model <name>` switches the session's model. A menu entry that did nothing would
/// re-create the fabrication T-51 closed.
pub const COMMANDS: &[&str] = &["/help", "/effort", "/model", "/quit"];

/// Commands fuzzy-matching `input` — `input` starts with `/`, and its non-`/` part is a
/// **subsequence** of the command's non-`/` part (so `/q` → `/quit`, `/ef` → `/effort`). A lone `/`
/// matches every command. Ranking is a **prefix hit first**, then shorter, then alphabetical: a
/// command the input is an actual prefix of outranks one it merely fuzzy-matches (`/e` ranks
/// `/effort` above `/help`, because the `e` in "h-e-lp" is only a subsequence). Without the prefix
/// term the shorter fuzzy match wins and Enter fires the wrong command.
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
    out.sort_by_key(|c| (!c.starts_with(input), c.len(), *c));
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
    fn a_lone_slash_offers_everything_and_tab_is_a_noop() {
        // Every command matches a bare `/` (the empty needle is a subsequence of anything), and the
        // dropdown shows them all.
        assert_eq!(matches("/").len(), COMMANDS.len());
        // Tab cannot extend `/`: it is already the longest common prefix of every command, so it
        // must leave the composer alone. The menu disambiguates instead.
        assert_eq!(complete("/"), None);
        assert_eq!(longest_common_prefix(COMMANDS).as_deref(), Some("/"));
    }

    #[test]
    fn an_ambiguous_stem_noops_and_a_unique_stem_completes() {
        // `/e` fuzzily matches `/effort`, `/help` AND `/model` — an `e` is a subsequence of each.
        // Their common prefix is just `/`, which does not extend `/e`, so Tab is a no-op (the
        // dropdown disambiguates). This is the subsequence matcher's behaviour, not prefix matching.
        assert_eq!(matches("/e"), vec!["/effort", "/help", "/model"]);
        assert_eq!(complete("/e"), None);
        // A longer, unambiguous stem completes outright.
        assert_eq!(complete("/ef").as_deref(), Some("/effort"));
    }

    #[test]
    fn a_prefix_match_outranks_a_shorter_fuzzy_match() {
        // The RULE, not the one case: when `input` is an actual prefix of a command, that command
        // must rank above any command it merely fuzzy-matches — even a shorter one. Ranking by
        // length alone put `/help` (5) over `/effort` (7), so `/e` + Enter ran the wrong command.
        let ranked = matches("/e");
        assert_eq!(ranked.first().copied(), Some("/effort"));
        // Among the non-prefix fuzzy matches, shorter still sorts first: `/help` (5) before
        // `/model` (6).
        assert_eq!(ranked.last().copied(), Some("/model"));
        // Two prefix hits still fall back to shorter-first.
        assert_eq!(matches("/").first().copied(), Some("/help"));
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

    /// #507: `/model` is served and is offered by the menu. `/m` narrows to it (the one command
    /// whose name starts with `m`), so Enter after `/model` reaches the real dispatch.
    #[test]
    fn model_is_on_the_menu() {
        assert!(COMMANDS.contains(&"/model"));
        assert_eq!(matches("/m"), vec!["/model"]);
        assert_eq!(complete("/mo").as_deref(), Some("/model"));
    }
}
