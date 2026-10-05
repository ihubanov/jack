# Provenance — tui — #78 composer input row

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-05 | `TuiUi` renders the composer prompt on its **own row** with an input area after the chevron (`❯ ` + a non-breaking cursor cell), so **ratatui emits the space** and the row reads `"❯ <space>…"` — the checklist needle `"❯ "`. A bare `❯ ` dropped the trailing space (ratatui writes only non-blank cells), so the row glued to the status as `"❯?…"` and the last M5 **GAP** (`main/composer-prompt`) persisted | Implements the observed composer **input row** (spec §4; the reference renders `❯\xa0 \n`). Verified by the strengthened test `a_fresh_renderer_paints_an_initial_frame` (asserts `"❯ "`) **and** a run through the merged gate | `docs/spec/tui/interactive.md` §4 | — |
