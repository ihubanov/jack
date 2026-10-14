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
/// unavailable (the reference keeps it in the advertised set). Unknown names are kept here and
/// simply match no registered tool when [`jack_tools::ToolSet::disallow`] runs.
#[must_use]
pub fn denied_names(disallowed: &[String]) -> BTreeSet<String> {
    split_names(disallowed)
        .into_iter()
        .filter(|name| !name.contains('('))
        .collect()
}
