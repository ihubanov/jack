# 199 — gate153 raced its own reply: it slept at the submit, waited on single samples, then re-sampled

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

`gate153_a_reply_leaves_one_theme_spacer_and_keeps_its_inner_blank` failed intermittently on the
public pr-gate `feature-tui` leg, on unrelated PRs (pr-185 run 48980374587, pr-190 run 48990680496,
pr-162 run 49019936646), each time passing on a re-run. The reported coordinate was the first
assertion of the block:

```rust
let one = idx(PARA_ONE).expect("the first paragraph is not on screen");
```

Three separate things in the gate allow the screen it reads to be the wrong one:

1. `sess.send(b"hi")` was followed by `std::thread::sleep(Duration::from_millis(80))` and then the
   submit. The sleep guesses that 80 ms is enough for the composer to take the typed text. Nothing
   observes that it did — on a loaded runner the Return can arrive against a composer still holding
   the previous buffer, so the turn submitted is not the one the gate is about.
2. The two waits that follow (`PARA_TWO`, then the tool badge `echo GAP790`) were `wait_until`, which
   returns on the FIRST frame satisfying the predicate. The reply arrives as a burst — prose, tool
   badge and surrounding frame paint in separate ticks — so the returned frame is the earliest and
   least complete one, not a settled screen.
3. The assertion then called `sess.grid_rows()`, which takes the grid lock a **second** time
   (`grid_rows` → `grid_text` → `self.grid.lock()`, `crates/jack-cli/tests/tui_pty.rs`). So the rows
   graded were never the rows the wait had seen: a frame landing between the wait and the read hands
   back a pre-reply screen, and the failure reads as a layout bug although the layout is correct.

Point 3 is the decisive one, and it is invisible in the assertion text — the message names a missing
paragraph, which is exactly what an early sample looks like. The failure signature is a race, not a
regression: the gate passed on three unrelated branches and failed on others that do not touch the
block renderer.

Same class as #617 and #532: wait on the condition, and let the verdict be read from the frame the
wait returned.

## The fix

All three defects are removed at once, and no assertion is weakened:

- the sleep becomes a `wait_settled` on the typed text **in the composer row** (the line carrying the
  theme's own lead, `[zoe] > ` or `❯`) — the state the Return actually reads;
- both remaining waits become `wait_settled`, i.e. the predicate satisfied for `FRAME_QUIET_MS` with
  the screen unchanged — a render signal, not a sample;
- the graded rows come from the settled frame itself (`settled.lines()`), so no second lock is taken
  and the rows cannot disagree with the wait that produced them.

One assertion is added rather than moved: a settled frame carrying the second paragraph while the
first is still missing now fails with its own message ("drawn out of order rather than late"), which
separates a genuine draw-order bug from the race this gate is meant to catch.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-12 | The gate is the only unwaited-sampling gate of its shape: an 80 ms sleep at the submit, `wait_until` single samples, then a re-sampling `grid_rows()` for the assertion | gate153 body | `crates/jack-cli/tests/tui_pty.rs` | read of the gate top to bottom |
| 2026-12-12 | `grid_rows()` is a fresh lock acquisition, not a view of the frame the wait saw | `Session::grid_rows` → `grid_text` → `self.grid.lock()` | `crates/jack-cli/tests/tui_pty.rs` | read of both helpers |
| 2026-12-12 | `wait_settled` grades a snapshot held for `FRAME_QUIET_MS` (200 ms) and returns `None` on expiry, so it narrows nothing — a real regression still fails at the shared deadline | `Session::wait_settled` → `wait_for_a_settled_frame` | `crates/jack-cli/tests/tui_pty.rs` | read of the settle primitive and both call-site idioms already in use (#532, gate117) |
| 2026-12-12 | 50 consecutive runs of the gate under 8× `yes` load, zero failures | Jetson `one-at-a-time`, `--exact` on the gate, burners killed by exact PID | `crates/jack-cli/tests/tui_pty.rs` | see the RESULT line recorded below |
