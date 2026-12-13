# Provenance — a promoted switch's output lands inside the fixture that reads it (#76)

**Measured, not ported.** Each claim is about what this tree's binary emits under its new defaults,
so each is settled by running the test against the shipped behaviour and reading the failure.

The #76 flip promoted 37 switches to `proven`/`on`. Three reds turned out not to be about the
switches they named, but about **promoted annotation arms appending text to the very tool result the
test uses as its memory cue**. The arms are #680's repeat note and #764's poll-loop note: both append
to a `Bash`/tool result, neither changes the recall machinery, and both were default-OFF when the two
rows below were written.

Run on `jetson-agx-orin`, `crates/jack-core/tests/s4_midturn_recall.rs`, whole binary per row except
where noted.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | **With the promoted defaults and nothing declined, the fixture's own repeated call stops sharing a cue.** The debug-witness row fires 3 associative recalls where it asserts 1, and the whitespace row 3 where it asserts 2. The extra query is the LAYOUT cue carrying `identical to call 1 with nothing changed since; its result was …` — the note is appended **to the result**, and the result is the cue, so the key no longer collapses the repeat. | Both rows: `assertion left == right failed … left: 3 right: 1` / `left: 3 right: 2`. | — (measurement) | — |
| 2026-12-13 | **Declining the memory switches alone does not fix it** — the note is not a memory switch. With `JACK_MEMORY_PREFETCH`, `JACK_MEMORY_HOTSET` and `JACK_COMPANION_MEMORY` all `0` the counts stayed at 3/3. An in-process `with_repeat_nudge(.. nudge: false)` took the debug row to 2 and the whitespace row to 3→2, i.e. one of the two appenders. | Three env declines, then the builder decline; counts read from the same two assertions. | — | — |
| 2026-12-13 | **`JACK_POLL_NUDGE` is the second appender, and the one that actually reds the whitespace row.** After the repeat note was declined, q1 was still `BASE` + the poll-loop guidance (`WatchOutput`, `Bash` with `run_in_background`), so the first result — the row's own `BASE` — came back annotated and no longer matched its `BASE`/`LAYOUT`/`WORD_SPLIT` triple. Declining both arms together turns the whole binary green (`3 passed; 0 failed`). | Query dump of the surviving recall's cue, then the binary run. Both declines are in-process, so no process-env racing. | — | — |

## The same class, on a pure resolver

`the_switch_accepts_only_truthy_values` (`crates/jack-cli/tests/session_setup_overlap_696.rs`) treats
`""`, `"maybe"` and `None` as OFF. The resolver is `!is_falsey(value)` and its own doc says "unset,
empty and every unrecognised value leave it on", so under the promoted default all three are ON and
only `0`/`false`/`no`/`off` opt out. The test is split into the truthy spellings, the promoted
default (unset, empty, unrecognised), and the explicit falsy opt-outs — no assertion weakened, the
`""` and `"maybe"` cases moved lists. Green: `1 passed; 0 failed`.

## What the code keeps

Nothing in `src/` changed for these four rows — this is a test-contract fix. The general rule it
leaves behind: **an annotation arm that appends to a tool result changes the cue any test derives
from that result**, so a row measuring cue identity must decline the annotators even when it is not
measuring them.
