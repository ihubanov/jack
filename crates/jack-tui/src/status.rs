//! Status line (issue #76, M5).
//!
//! **Exactly one element is pinned by observation** (`docs/spec/tui/interactive.md` §4): the
//! effort token **`● <level> · /effort`**. **§5 marks the rest NOT reproduced** — the model name,
//! context usage, cost, and the `/model` picker were not captured — so they are **held, not
//! inferred** here.
//!
//! **Restorable again (#213).** The token ends in **`/effort`**, and `/effort` is now **intercepted
//! and answered by Jack** — the reason it was withheld (#145: the control did not exist) is gone, so
//! drawing it advertises a command that is real. Wiring it into the status row needs the resolved
//! effort level to reach the renderer (a `TuiUi` setter), which is the remaining step; the widget
//! still matches its pinned string. The reference's `? for shortcuts` hint stays dropped — there is
//! still no shortcuts overlay to open.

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
