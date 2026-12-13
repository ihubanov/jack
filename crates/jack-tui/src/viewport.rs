//! The one scrolling viewport behind every list that can outgrow its box (#253).
//!
//! Three surfaces offer a list longer than the rows they have — the slash/path completion
//! dropdown, and the `/resume` session picker — and each clamped its cursor to `0..len` with no
//! offset at all. The cursor therefore walked off the bottom of the screen and the highlight
//! vanished: the operator could move a selection they could no longer see.
//!
//! The fix is one rule, kept here so every surface scrolls the same way instead of three
//! near-copies drifting apart: **the selection stays inside the window, and the window follows
//! it.** `offset` is the index of the first drawn row.
//!
//! Deliberately not a widget. It holds no state and needs no ratatui type — it is arithmetic over
//! `(len, sel, height)` that a unit test can call directly, which is what keeps the pty gates from
//! being the only thing standing between this and a silent regression.

/// The first row to draw so that `sel` is visible in a window of `height` rows.
///
/// `prev` is the offset the caller used on the previous frame. Keeping it when the selection is
/// already inside the window is what makes `Up`/`Down` past an edge scroll by exactly one row
/// rather than jumping the selection to the middle of the box.
///
/// Saturating throughout: a zero-height window (a tiny terminal, or a frame before layout ran)
/// yields a valid offset rather than a panic.
#[must_use]
pub fn offset_for(len: usize, sel: usize, height: usize, prev: usize) -> usize {
    if len == 0 || height == 0 {
        return 0;
    }
    let height = height.min(len);
    let max_offset = len - height;
    // The furthest offset that still shows `sel` — the selection must sit at or below the top.
    let lowest = sel.min(max_offset);
    // The nearest offset that still shows `sel` — the selection must sit at or above the bottom.
    let highest = sel.saturating_sub(height - 1);
    prev.clamp(highest, lowest)
}

/// The rows to draw, and whether anything was cut off above or below.
///
/// The hints are returned rather than formatted so each surface can render its own, and they are
/// derived from the same offset the slice uses — a hint can never claim more is hidden than is.
#[must_use]
pub fn window(len: usize, sel: usize, height: usize, prev: usize) -> (usize, usize, bool, bool) {
    let start = offset_for(len, sel, height, prev);
    let end = (start + height).min(len);
    (start, end, start > 0, end < len)
}

/// The window for a list where ONE row (`selected`) draws taller than the others (#253).
///
/// The highlighted row in the slash menu expands into its full description and usage, so counting
/// a row as one line would hide the tail of the very text the expansion exists to show. `sel_rows`
/// is that row's real height; every other row is one line. The returned height is in ROWS, and the
/// caller must budget the expansion inside `height` — on a terminal too short for it, cap it and
/// let the caller clip with `…` rather than dropping the row entirely.
///
/// Returns `(start, end, above, below, sel_rows_fitted)`.
#[must_use]
pub fn window_expanded(
    len: usize,
    sel: usize,
    height: usize,
    prev: usize,
    sel_rows: usize,
) -> (usize, usize, bool, bool, usize) {
    if len == 0 || height == 0 {
        return (0, 0, false, false, 0);
    }
    // The expansion may never eat the whole window: at least one other row of context survives,
    // and on a window of one row the expansion simply is the window.
    let extra = sel_rows.saturating_sub(1);
    let sel_fitted = extra.min(height.saturating_sub(1)).min(extra);
    // The budget `window` takes is in ROWS, so the expansion's lines and the hint lines come OUT
    // of it — two hints, since both can be true at once (`above` and `below`). Handing `window`
    // the band unchanged made it return a full band of rows AND the expansion on top, which is
    // more lines than there is band: the overflow fell off the bottom and took the last rows with
    // it, so scrolling to the end lost the very row it was scrolled to reach.
    let row_budget = height.saturating_sub(sel_fitted).saturating_sub(2).max(1);
    let (start, end, above, below) = window(len, sel, row_budget, prev);
    (start, end, above, below, sel_fitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_list_that_fits_never_scrolls() {
        assert_eq!(offset_for(5, 0, 10, 0), 0);
        assert_eq!(offset_for(5, 4, 10, 0), 0);
    }

    #[test]
    fn walking_off_the_bottom_scrolls_by_one_row() {
        // Height 3 over 10 rows: row 3 is the first that does not fit, and the window must move
        // exactly one row to reveal it — not centre it.
        assert_eq!(offset_for(10, 2, 3, 0), 0);
        assert_eq!(offset_for(10, 3, 3, 0), 1);
        assert_eq!(offset_for(10, 4, 3, 1), 2);
    }

    #[test]
    fn walking_off_the_top_scrolls_back_by_one_row() {
        assert_eq!(offset_for(10, 4, 3, 2), 2);
        assert_eq!(offset_for(10, 3, 3, 2), 2);
    }

    #[test]
    fn the_bottom_of_the_list_cannot_scroll_past_the_end() {
        assert_eq!(offset_for(10, 9, 3, 0), 7);
    }

    #[test]
    fn the_top_cannot_scroll_below_zero() {
        assert_eq!(offset_for(10, 0, 3, 99), 0);
    }

    #[test]
    fn a_selection_already_on_screen_keeps_the_window_still() {
        // `prev` is honoured: a redraw that does not move the cursor must not jump the list.
        assert_eq!(offset_for(10, 5, 5, 3), 3);
    }

    #[test]
    fn jumping_to_the_end_scrolls_the_window_to_show_it() {
        assert_eq!(offset_for(100, 99, 10, 0), 90);
        assert_eq!(offset_for(100, 0, 10, 90), 0);
    }

    #[test]
    fn a_zero_height_window_is_not_a_panic() {
        assert_eq!(offset_for(10, 5, 0, 3), 0);
        assert_eq!(offset_for(0, 0, 5, 0), 0);
    }

    #[test]
    fn the_window_reports_what_it_cut() {
        let (start, end, above, below) = window(10, 9, 3, 0);
        assert_eq!((start, end), (7, 10));
        assert!(above);
        assert!(!below);

        let (start, end, above, below) = window(10, 0, 3, 0);
        assert_eq!((start, end), (0, 3));
        assert!(!above);
        assert!(below);
    }

    #[test]
    fn a_window_taller_than_the_list_clips_to_the_list() {
        let (start, end, above, below) = window(4, 1, 10, 0);
        assert_eq!((start, end), (0, 4));
        assert!(!above);
        assert!(!below);
    }
}
