# Provenance — tui — #835 the footer notice marquees instead of being cut

**Provenance class: `operator-specified` — the behaviour is the operator's own request in the
issue, so nothing here was read off a reference.** The issue names the animation, its holds and
its pace; what is Jack's is the carrier (the row's dim-detail token, the ping-pong arithmetic).

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-07 | **A footer notice wider than the bar scrolls as a PING-PONG marquee — hold, scroll left, hold, scroll back, repeat — so the whole sentence becomes readable, where a bare edge clip left the tail unreachable.** The example is the issue's own: `the model's reply was unusable (the model repeated itself without answering) and its retry was unusable too; th…`. Ordered by the issue: hold ~1.5 s at each end, scroll at ~8–10 cols/s. Encoded as `MARQUEE_HOLD_FRAMES = 45` and `MARQUEE_FRAMES_PER_COLUMN = 3` at the splash timer's own `ANIM_FPS = 30`, giving 1.5 s and ~9 cols/s. The window cuts on BOTH edges and spends its `…` marks out of the same budget, so a scrolled slice can never overflow the row the way a bare `skip(offset)` would. | `docs`-less: the issue text (`projects/13/issues/835`) plus unit tests `tui::tests::an_over_long_notice_scrolls_to_its_tail_and_back` (tail arrives through a real frame, then the head returns) and `a_fitting_notice_never_moves`. | — | — |
| 2026-12-07 | **Only the MESSAGE scrolls; the row's leading context — spinner, verb, elapsed — is held fixed**, so a long notice does not trade away the operator's only sign the turn is alive. The leading spans' width (each plus its ` ` separator) is reserved out of the bar before the window is sized, and the trailing spans are re-appended after it. With nothing trailing there is nothing to reserve. | `tui::tests::the_leading_context_stays_fixed_while_the_notice_scrolls` — 400 ticks, asserting the row still starts with the verb it started with. | — | — |
| 2026-12-07 | **Typing pauses it, and a fitting notice never ticks.** The driver's condition is `overflowing AND composer empty`, so the row is never redrawn under the caret mid-edit and an idle session with a short message runs no frames. The frame counter is reset by `set_live_notice`, so a NEW message starts at its head; the offset is derived, never stored, so a clear needs no cleanup. | `tui::tests::typing_pauses_the_marquee_at_80_and_160_columns` (both widths the issue names) and `a_fitting_notice_never_moves`. | — | — |

**The gate found while implementing this: `animate` is about the STARTUP ART** (no resume, a
primary rendition, `ui.splash = full`). The marquee spawn was first nested inside it, which left an
over-long notice permanently cut at its head in a resumed session, under `ui.splash = compact`/`off`,
and under a NO_COLOR/irc rendition — three cases the issue's behaviour plainly covers. It is now
ungated; the tick only advances a counter and the draw still decides for itself whether to paint.

**Gap found after that landed: the RENDERER shipped without a DRIVER.** `marquee_tick` had no caller
outside this file's own unit tests, so every row above passed while a real session painted frame 0
forever and an over-long notice stayed cut — the issue's whole complaint. Observed by grepping the
tree for `marquee` and finding hits only at the tick's definition and in `tui.rs` tests. The driver is
now `marquee_scrolls()` (the decision: false on no notice, a fitting notice, a half-typed composer, an
open dialog or list panel, a running splash, or reduced motion via `JACK_SPINNER=static`) plus
`marquee_advance()` (a tick with no repaint), stepped from the turn loop's EXISTING ticker — halved,
because that ticker is 60 Hz for the spinner's fade while the hold and pace constants are calibrated
in the load animation's 30 fps. Covered at the seam by
`tui::tests::the_driver_gate_stops_the_marquee_for_every_reason_to_hold_still` (every reason to hold,
each asserted true-then-false so a gate stuck `false` cannot pass) and `the_footer_gate_is_not_a_constant`
(one string that fits a 200-column bar and overflows a 40-column one), and end to end by
`crates/jack-cli/tests/tui_pty.rs::accept_835_an_over_long_notice_scrolls_so_the_tail_becomes_readable`
and `accept_835_a_fitting_notice_stays_put`.

**Non-coverage:** the animation is frame-indexed, not wall-clock, so a slow render slows the scroll
rather than dropping columns; and the pace is asserted by the constants' derivation, not by a
timed screen capture.

**Harness lesson the pty rows taught (three red rounds, all the TEST's fault, feature correct every
time).** A status row carries the spinner, which animates on its own frame clock whether the marquee
runs or not, so a whole-row comparison fails on a correctly PAUSED marquee — the first red printed
two rows identical but for `ᵒ°ᵒ` vs `°ᵒ∘`. Cutting the row at a separator was the next try and also
wrong: the row is `<notice> · jack <spinner> Thinking…` when it OVERFLOWS but
`jack <spinner> Thinking… · 1 monitor (…)` when it FITS, so no single boundary exists and the split
handed back the whole row for the fitting case — the second red. `notice_part` then kept only the
ASCII, and leaves the notice's own words, scrolled tail included. Anything measuring this row should
compare through it rather than on the row.

**A third red, and the ASCII assumption behind it.** `notice_part` filtered on the belief that every
spinner glyph is non-ASCII. Most are, but `SPINNER_FRAMES` in `crates/jack-tui/src/status.rs` draws
three of its eight `wave3` frames with an ASCII `.` (frames 0, 6 and 7), so on those frames a dot
survived the filter and shifted the compare by a column — `jack  . Thinking` against
`jack   Thinking` — and `accept_835_a_fitting_notice_stays_put` failed roughly one run in three.
Found only after two VACUOUS local runs: `tui_pty.rs` opens with `#![cfg(all(feature = "tui",
unix))]`, so without `--features tui` the file compiles to zero tests and prints a hollow
`test result: ok. 0 passed` that reads as a pass. With the feature on, the failure reproduced 1 in 3
on the Jetson. The filter now drops a frame structurally instead: a run of exactly three cells from
the spinner's five-glyph set, followed by a space and a `SPINNER_VERBS` word, is the spinner and
nothing else. The notice's own `.` and `o` survive, since only a frame-length run with a verb behind
it matches. Also stale in this page: `▸` no longer appears in either row shape.
