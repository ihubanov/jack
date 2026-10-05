# Provenance — tui — #78 startup frame

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `TuiUi` paints an **initial frame on construction** (#78): `TuiUi::new` now calls `draw()` once, so a freshly-started interactive session shows its chrome **before the first event**. Before this, a fresh session painted nothing and the #78 PTY gate captured `jack-screen.txt` = **0 bytes**, so the parity table scored 23 rows of "reference: no, jack: no" — agreement on **absence** | Design/liveness fix — reproduces no reference behavior (a real TUI paints before input). Graded by the in-crate test `a_fresh_renderer_paints_an_initial_frame` **and** the #78 gate re-run: `jack-screen.txt` went 0 → **934 bytes** with the fix | `docs/spec/tui/interactive.md` (#72) | — |
