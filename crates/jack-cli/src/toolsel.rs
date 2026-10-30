//! The tool-selection surface: `--allowed-tools` / `--allowedTools` and
//! `--disallowed-tools` / `--disallowedTools` (#164, surface parity S2).
//!
//! Both flags are TWINS in the declared gap list: the kebab and camelCase spellings are ONE
//! option, and each accepts a comma- **or** space-separated list of tool names and is
//! repeatable. The semantics below are pinned from the running reference by execution (a local
//! capture gateway recorded the request `tools` array; `docs/spec/perm/permission-model.md`
//! §2.1), never read from its source.
//!
//! - `--allowed-tools` is a **pre-approval list**, NOT a whitelist: a tool that is not named is
//!   **not** removed. Jack records the pre-approval as `Allow` rules in its permission engine;
//!   because Jack's default engine already allows, this changes nothing observable — exactly the
//!   reference's `--allowedTools Read` → "Bash still ran".
//! - `--disallowed-tools` **removes** the named tool(s) from the session: the tool is dropped
//!   from the advertised set and its dispatch returns the observed "No such tool available"
//!   outcome. A bare tool name only — a scoped `name(pattern)` entry is invocation-scoped and
//!   does **not** remove the tool; an unknown name is silently ignored.
//! - when the same tool is both allowed and disallowed, the **deny wins** (regardless of order).

use std::collections::BTreeSet;

/// Split flag values into tool names: each value is split on commas, entries are trimmed, and
/// blanks are dropped. The space-separated half of the syntax is the flag's own multi-value
/// form (each space-separated token arrives as its own value), so it needs no handling here.
#[must_use]
pub fn split_names(values: &[String]) -> Vec<String> {
    values
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// The tool names `--disallowed-tools` REMOVES: the split names that are bare tool names, i.e.
/// carry no `(`. A scoped entry such as `Bash(git:*)` is dropped — it does not make the tool
/// unavailable (it stays in the advertised set). Unknown names are kept here and
/// simply match no registered tool when [`jack_tools::ToolSet::disallow`] runs.
#[must_use]
pub fn denied_names(disallowed: &[String]) -> BTreeSet<String> {
    split_names(disallowed)
        .into_iter()
        .filter(|name| !name.contains('('))
        .collect()
}

// The items below are consumed by the two launch paths only — the `-p`/held turn
// (`live-transport`) and the interactive runner (`tui`) — so they carry the same
// `any(feature = …)` gate `main.rs` puts on those modules. The default build's one toolsel
// consumer is `--dump-tools`, whose removal half needs just `denied_names`; without the gate
// `cargo clippy` reds the default target with `-D dead-code`.
/// The tool names `JACK_PERM_DENY` denies (comma-separated, blanks dropped).
///
/// Deliberately the same split the permission engine uses to build its `Deny` rules, so a name
/// cannot be denied to the engine and unknown to the dispatch gate.
#[cfg(any(feature = "live-transport", feature = "tui"))]
#[must_use]
pub fn env_deny_names() -> Vec<String> {
    std::env::var("JACK_PERM_DENY")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .collect()
}

/// The refusal text a `JACK_PERM_DENY` rule carries. ONE definition: the engine's `Deny` reason
/// and the dispatch gate's answer must be byte-identical, or the same denial reads differently
/// depending on whether a tool reached the engine.
#[cfg(any(feature = "live-transport", feature = "tui"))]
#[must_use]
pub fn env_deny_reason(name: &str) -> String {
    format!("Permission to use {name} has been denied (JACK_PERM_DENY).")
}

/// The session's prohibited tools, split by SOURCE because the two sources are observably
/// different: `--disallowed-tools` **removes** a tool (absent from the request, dispatch answers
/// exactly like an unregistered name), while `JACK_PERM_DENY` is a permission rule (the tool stays
/// advertised and dispatch refuses the call with the rule's reason).
///
/// The two are one value so every consumer — the advertised surface, the deferred pool, and the
/// dispatch gate — reads the same decision instead of recomputing half of it (#348). Gated to the
/// two launch paths (`live-transport`, `tui`), the only consumers of the runtime decision; the
/// default build's `--dump-tools` needs `denied_names` alone.
#[cfg(any(feature = "live-transport", feature = "tui"))]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeniedTools {
    removed: BTreeSet<String>,
    env_denied: BTreeSet<String>,
}

#[cfg(any(feature = "live-transport", feature = "tui"))]
impl DeniedTools {
    /// Resolve from the launch's `--disallowed-tools` values and the session's mode.
    ///
    /// `bypass` is the most permissive mode, which short-circuits EVERY permission rule
    /// (`docs/spec/core/cli-surface.md` §3), so `JACK_PERM_DENY` contributes nothing there.
    /// The removal half is a *surface* edit rather than a permission, so it still applies: the
    /// reference drops the tool from the request in every mode.
    #[must_use]
    pub fn resolve(disallowed: &[String], bypass: bool) -> Self {
        let env_denied = if bypass {
            BTreeSet::new()
        } else {
            env_deny_names().into_iter().collect()
        };
        Self {
            removed: denied_names(disallowed),
            env_denied,
        }
    }

    /// Resolve from already-split parts — the seam tests drive without touching the process
    /// environment (`std::env::set_var` is process-global and racy under the parallel harness).
    #[cfg(test)]
    #[must_use]
    pub fn from_parts(removed: BTreeSet<String>, env_denied: BTreeSet<String>) -> Self {
        Self {
            removed,
            env_denied,
        }
    }

    /// The tools `--disallowed-tools` removes: absent from the advertised surface and the
    /// deferred pool, so no loader can re-register one.
    #[must_use]
    pub fn removed(&self) -> &BTreeSet<String> {
        &self.removed
    }

    /// The tools `JACK_PERM_DENY` denies (the permission-rule half). The LEAD keeps these
    /// advertised so a call produces the engine's rule text; a spawned child (#356) omits them
    /// from its advertised surface — a child is a fresh request a model can be steered to call,
    /// so it is never offered a tool the session denied. Dispatch still answers with
    /// [`env_deny_reason`] because the child's `DenyRunner` is outermost.
    #[must_use]
    pub fn env_denied(&self) -> &BTreeSet<String> {
        &self.env_denied
    }

    /// The observed outcome for a denied call, or `None` when the tool may run.
    ///
    /// `ignore_env` drops the permission-rule half: the interactive LIVE bypass toggle
    /// (`shift+tab`) makes `JACK_PERM_DENY` inert mid-session, but cannot un-remove a tool the
    /// launch already dropped.
    ///
    /// A removed tool answers exactly like an unregistered one (`No such tool available: <name>`)
    /// because removal IS unavailability; an env-denied tool answers with the engine's own rule
    /// text, so one denial never reads two ways.
    #[must_use]
    pub fn refusal(&self, name: &str, ignore_env: bool) -> Option<String> {
        if self.removed.contains(name) {
            return Some(format!("No such tool available: {name}"));
        }
        if !ignore_env && self.env_denied.contains(name) {
            return Some(env_deny_reason(name));
        }
        None
    }
}

#[cfg(all(test, any(feature = "live-transport", feature = "tui")))]
mod tests {
    use super::*;

    fn names(values: &[&str]) -> BTreeSet<String> {
        values.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn the_two_deny_sources_keep_their_own_outcomes() {
        let denied = DeniedTools::from_parts(names(&["Agent"]), names(&["SendMessage"]));
        assert_eq!(
            denied.refusal("Agent", false).as_deref(),
            Some("No such tool available: Agent"),
            "a removal answers like an unregistered tool"
        );
        assert_eq!(
            denied.refusal("SendMessage", false).as_deref(),
            Some(env_deny_reason("SendMessage").as_str()),
            "a permission rule answers with the engine's own text"
        );
        assert_eq!(denied.refusal("Bash", false), None);
    }

    #[test]
    fn a_removed_tool_is_absent_from_the_removal_list_and_nothing_else() {
        let denied = DeniedTools::from_parts(names(&["find_tools", "Bash"]), names(&["Write"]));
        assert_eq!(denied.removed(), &names(&["find_tools", "Bash"]));
        // The permission half is NOT part of the removal list: the tool stays advertised.
        assert!(!denied.removed().contains("Write"));
    }

    #[test]
    fn bypass_silences_the_env_rule_but_not_the_removal() {
        let by_launch = DeniedTools::resolve(&["Agent".to_string()], true);
        assert!(by_launch.removed().contains("Agent"));
        assert_eq!(
            by_launch.refusal("Agent", true).as_deref(),
            Some("No such tool available: Agent")
        );
    }

    #[test]
    fn ignore_env_is_the_live_bypass_half() {
        let denied = DeniedTools::from_parts(BTreeSet::new(), names(&["mcp__x__y"]));
        assert!(denied.refusal("mcp__x__y", false).is_some());
        assert_eq!(denied.refusal("mcp__x__y", true), None);
    }

    #[test]
    fn scoped_entries_are_not_removals_but_env_names_are_denials() {
        let denied = DeniedTools::resolve(&["Bash(git:*)".to_string()], false);
        assert!(!denied.removed().contains("Bash(git:*)"));
        assert!(!denied.removed().contains("Bash"));
    }
}
