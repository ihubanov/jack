//! Status line (issue #76, M5).
//!
//! **Exactly one element is pinned by observation** (`docs/spec/tui/interactive.md` §4): the
//! effort token **`● <level> · /effort`**. **§5 marks the rest NOT reproduced** — the model name,
//! context usage, cost, and the `/model` picker were not captured — so they are **held, not
//! inferred** here.

/// The pinned status-line effort token (§4): `● <level> · /effort`.
///
/// The observed instance is `● high · /effort`; the level label is supplied by the caller — the
/// full level set is **not** pinned (only `high` was observed, so no enum is invented).
#[must_use]
pub fn effort_status_token(effort_level: &str) -> String {
    format!("● {effort_level} · /effort")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Matches the exact string pinned in `interactive.md` §4 (the `--pty` capture line).
    #[test]
    fn matches_the_pinned_effort_token() {
        assert_eq!(effort_status_token("high"), "● high · /effort");
    }
}
