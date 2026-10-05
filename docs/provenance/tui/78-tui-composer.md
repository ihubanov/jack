# Provenance — tui — #78 composer prompt

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `TuiUi::draw` renders the **composer prompt** `❯ ` and a status row (`? for shortcuts · ● high · /effort`) under the transcript pane (#78). Before this the TUI painted only a **bordered empty box** — `is_live(jack-screen.txt)` (needle `["❯"]`) returned **FALSE** and a re-run scored INVALID, not a pass. The **liveness criterion is rendering the UI, not byte count** | Implements the observed main-UI tokens (`docs/spec/tui/interactive.md` §4: composer `❯ `, the `? for shortcuts` hint, the `● high · /effort` effort token — the token via #76's `status::effort_status_token`). Graded by the strengthened test `a_fresh_renderer_paints_an_initial_frame` (asserts `❯`) **and** a run through the merged scorer | `docs/spec/tui/interactive.md` §4 | — |
