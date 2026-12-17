# #436 — gate160 composer-label wait (torn frame)

`gate160_a_reply_starts_on_its_nick_row_and_leaves_no_trailing_blank` panicked on CI at
`crates/jack-cli/tests/tui_pty.rs:22256:18`: `the irc composer label \`[nick] > \` is not on screen`
(feature-tui job, public main `e9c6a40b4`, 2026-12-16 14:06Z; 237 passed, 1 failed; a re-run of the
same sha passed).

**Observation.** The gate awaited part of the screen — `wait_until(|s| grid_text() contains last &&
GAPTOOLZ && "] <jack>")` — and then took ONE bare `sess.grid_rows()` snapshot from which it read the
composer label `[zoe] > ` via `.expect(...)`. `draw()` in `crates/jack-tui/src/tui.rs` erases
(`term.clear()`) before repainting top-down (when `working.is_none() && (!child_frame ||
cadence_expired)` or `take_full_repaint()`), so a snapshot after the wait can be a TORN frame that
carries the reply rows but not yet the composer row. The submit also still used the old fixed-timing
`send(b"hi"); sleep(80ms); send(b"\r")`, and the tail of the gate had a hand-rolled `400 × 25 ms`
poll loop that re-took `grid_rows()` until `] <jack>` appeared.

**Change.** `submit_prompt("hi")` (waits for the composer echo — the key reader consumed the bytes,
then sends Enter); one `wait_settled` frame requiring the reply text, `GAPTOOLZ`, the nick row and
`[zoe] > ` all on the SAME settled frame, with `rows` and `cont_col` read from that single frame;
the hand-rolled poll loop replaced by the harness wait. All layout assertions (nick-row text,
continuation indent, no trailing blank, paragraph-break count; one/multi at 80/160 cols) unchanged.

| Date | Finding | Measurement | Spec / design | Graded by |
|---|---|---|---|---|
| 2026-12-16 | **The composer-label wait raced a torn repaint.** A bare `grid_rows()` snapshot taken after a partial `wait_until` could miss the composer row that a `term.clear()` + top-down repaint had not drawn yet; under CI load the gate panicked on `[nick] > ` while the same sha passed on re-run. | CI: `panicked at crates/jack-cli/tests/tui_pty.rs:22256:18: the irc composer label \`[nick] > \` is not on screen`; single-test Jetson run: `gate160 ... ok`, 1 passed, 3.32 s | `#442` settled-frame rule (`FRAME_QUIET_MS`, `wait_for_a_settled_frame`) | `tui_pty` gate `gate160_a_reply_starts_on_its_nick_row_and_leaves_no_trailing_blank` (Jetson, `--features tui`: 1 passed, RC 0) |
