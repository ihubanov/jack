# Provenance — tui — T-10 the composer caret model

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-12 | The composer is edited through a **caret model** (`crates/jack-tui/src/composer.rs`): `Char` inserts *at* the caret, `Backspace`/`Delete` remove before/at it, `Left`/`Right`/`Ctrl-Left`/`Ctrl-Right`/`Home`/`End` move it. The caret reaches the renderer via `TuiUi::set_composer_caret` (`crates/jack-tui/src/tui.rs`), which the draw parks the terminal cursor at. Before this the composer was a bare `String` whose `composer_cursor` was written **only** by the mouse click handler, so the caret never advanced while typing and `Backspace` always removed the tail. | **operator-specified**, NOT observed — `docs/TUI_ARCHITECTURE_SPEC.md` §3.2 names the cursor operations; the behaviour is a **specification**, not an execution of the reference. Jack's own: the pure model and the key→motion binding (`Ctrl-Left`/`Ctrl-Right` for words is a conventional readline choice the spec does not pin) | `docs/TUI_ARCHITECTURE_SPEC.md` §3.2 | — |
| 2026-10-12 | Graded by `crates/jack-tui/src/tui.rs::tests::set_composer_caret_places_the_caret_mid_text` (the caret lands mid-text, not at the tail) and the `composer::tests::*` model tests (insert-at-caret, delete-back-anywhere, forward-delete, word motions, home/end). | Jack's own; the model is pure and unit-tested directly | — | — |

## Non-coverage (state honestly)

- **Not yet a pty gate.** The caret model is covered by `crates/jack-tui` unit tests; a pty gate that
  types, moves the caret left, and types again (so the second run of text lands _before_ the first)
  is not yet written.
- **kill-to-line-start/end (`Ctrl-K`/`Ctrl-U`) is not wired.** §3.2 lists
  `deleteToLineStart`/`deleteToLineEnd`; only the motions and back/forward delete are implemented.
- **The word-motion keys are Jack's choice.** §3.2 names the operations (`moveWordLeft`/`Right`),
  not their key bindings; `Ctrl-Left`/`Ctrl-Right` is a conventional choice, not an observation.
