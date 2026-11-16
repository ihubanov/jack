# Spec: the model's task list — a full-frame view behind `ctrl+t` (#295/U7)

**Area:** `area::tui` · **Issue:** #295 (row U7) · **Status:** Jack design, witnessed by renderer
tests, a real-pty gate and a committed 160×40 capture (no reference observation for this row)
**Observed build:** — none. The reference's shape (`◼ in progress / ◻ open / ✔ done`, toggled with
`ctrl+t`) is the issue's own report (#295 U7); the reference CLI was not launched to pin this row, so
every string below is Jack's own.
**Anchor:** every `path:line` is declared at **`363db364`** (`origin/main` when this page was written).
**Companion pages:** `transcript-repaint.md` (row hygiene shared with every transcript row),
`statusline.md` (the footer row that carries the `tasks` chip).

> Clean-room reference material. No reference source was read and no reference binary was run; every
> claim below is an observation of Jack's own renderer, its own tests, or a recorded pty grid.

---

## 1. Where the list comes from: the call's arguments, not its result

A checklist reaches the renderer from exactly one place — a `TodoWrite` call's **arguments**, at
request time. `capture_tasks` (`crates/jack-tui/src/tui.rs:3523`) reads the `todos` array and nothing
else, and is reached from the `name == "TodoWrite"` arm of the request handler (`:6783`), the only
point where the renderer sees tool arguments at all.

This is deliberately *not* the tool-result path. A tool RESULT travels through the tool's return
value; a task list does not exist on disk to read back, so a capture of one has to be the arguments.
Three rules follow from that seam, and each is a choice rather than an accident:

- **A missing array is not an empty list.** `todos` absent, or present but not an array, returns
  early (`:3524-3526`) and leaves the previous list untouched. A malformed call must not erase a list
  the operator is reading.
- **An item without `content` is skipped, not drawn empty** (`:3529-3530`) — `filter_map` with `?`,
  so there is no blank row to mistake for an item the model named and never filled in.
- **A missing `status` defaults to `pending`** (`:3531-3534`) rather than dropping the item.

The list lives in `tasks: Mutex<Vec<TaskItem>>` (`:883`, zeroed at `:1176`); the `TaskItem` struct
(`:527`) keeps `content` and `status` verbatim. An unrecognised status renders as pending **rather
than vanishing**, so a newer tool spelling shows up as an item instead of disappearing from the
operator's view (`:521-526`).

## 2. The key, and its refusal to be a dead key

`ctrl+t` maps to `ComposerKey::ToggleTaskList` (`crates/jack-tui/src/keymap.rs:717`, variant `:442`,
name parsed at `:520`, key const `:204`) and reaches `toggle_task_list` (`tui.rs:3550`), which is a
**no-op on an empty list** (`:3551-3554`).

That refusal is the point. Opening a bare box is the dead-key class this tree bans (#145/T-50): a key
that answers with an empty frame teaches the operator the key is broken. The same rule governs the
advertising — the idle footer names `<key> tasks` **only when `task_count() > 0`**
(`:4954-4958`, chip built from the live binding at `:4955`), so a session that never uses
`TodoWrite` renders exactly the footer it rendered before this slice existed.

Both the hint and the panel read the binding from the **live** keymap table, so a rebound
`toggle-task-list` is named under its new key, and an unbound one drops the hint instead of
advertising a `ctrl+t` that would do nothing.

## 3. The panel is a view of its own, not an overlay

While `task_list_open` (`:885`, starts `false` at `:1177`) is true, the panel is drawn and **replaces
the conversation** (`:4355-4403`) rather than covering a chat row the operator is reading — the same
full-frame posture as the card pager and the background-task list. The frame is square-cornered
(`Block::default().borders(Borders::ALL)`), which is what tells a reader this is a view and not an
overlay: the rounded corners belong to the overlays.

Two consequences the code makes explicit:

- **The composer prompt is gone.** The panel returns before any chat row is painted (`:4403-4407`),
  so a `❯` on screen means the keypress was ignored — this is the mutant detector §5 relies on.
- **A panel emptied underneath itself closes.** If the list is emptied while the panel is open
  (`TodoWrite` with no items), the flag is written back to `false` (`:4366-4369`) instead of leaving
  a view of nothing.
- **Stale click targets are cleared** (`:4406`), exactly as the pager does, so a press cannot be
  stolen by a hit row from the previous frame.

The flag is read into a local **before** the mutex is used (`:4363`), because the empty branch above
writes that same flag through the same non-reentrant `Mutex`.

## 4. The title, and the three marks

The title is `task list · N` followed by ` · <key> to close` when the key is bound
(`:4375-4385`), where `N` is `tasks.len()` and the close key comes from the live table (`:4379`). The
committed capture reads:

```
┌task list · 3 · ^T to close───────────────────────────────────────────────────────┐
│✔ TASK_ALPHA_DONE                                                                 │
│◼ TASK_BETA_NOW                                                                   │
│◻ TASK_GAMMA_NEXT                                                                 │
└──────────────────────────────────────────────────────────────────────────────────┘
```

The three marks answer one question — *what is still open?* — and are **distinct**, one per status
(`:4390-4394`):

| status | mark | tone |
|---|---|---|
| `completed` | `✔` U+2714 | `Token::Success` |
| `in_progress` | `◼` U+25FC | `Token::SpeakerJack` |
| anything else | `◻` U+25FB | `Token::DimDetail` |

Each row is `{mark} {content}`, one item per row, no wrapping into a second item's line.

## 5. What is graded, and where

At the renderer seam (`crates/jack-tui/src/tui.rs::tests`):

- `a_session_with_no_task_list_draws_no_key_and_no_panel` (`:12665`) — a fresh session has no list,
  the footer does not advertise the key, and `ctrl+t` opens nothing.
- `a_todo_write_call_fills_the_task_list_and_ctrl_t_draws_it` (`:12692`) — drives a real `TodoWrite`,
  asserts the open panel carries every item with its mark, and that the same key closes it.
- `the_task_panel_close_hint_follows_the_live_binding` (`:12767`) — the close hint is the live one.
- `the_task_list_panel_replaces_the_frame_instead_of_overlaying_it` (`:12923`) — the frame holds no
  chat row while the panel is open.

Through the shipped binary: `crates/jack-cli/tests/tui_pty.rs::gate100_ctrl_t_draws_the_models_task_list`
(`:13873`), not `#[ignore]`d and run in CI — it asserts the list did **not** draw itself without the
key, opens it with `ctrl+t`, requires the panel title, all three items and three distinct marks, then
closes it and requires the composer back.

The parity gate judges a capture with `check_task_list`
(`conformance/tools/tui_parity_gate.py:2169`), called from `.gitlab-ci.yml` rather than re-typed
there, and driven by `conformance/tools/tui_parity_task_list_script.txt`. It reads the RAW
`key-ctrl-t.raw.txt` grid and requires, each failing on its own: no composer `❯` (the keypress was
honoured), no rounded `╭╮╰╯` corner (this is not an overlay), a `┌task list · N` title flush on the
square border, `N` equal to the number of items the mock served, and one body row per item carrying
**that item's own** mark — the renderer's mapping, not a second copy of it.

## 6. Non-coverage

1. **Colour is not carried by the capture.** A pty grid is monochrome, so the per-status tones are
   graded at the renderer seam, not by the grid — the same limitation `gate100` already records.
2. **No capture exercises a rebound key.** The T-50 derivation is graded by
   `the_task_panel_close_hint_follows_the_live_binding`, not by a pty grid.
3. **The capture is one shape, not every shape.** `capture-160x40-u7/004-main-g30f6e27a/` holds the
   three-status list at 160×40; a very long `content` string, and a list long enough to overflow the
   frame, are not captured here.
4. **No compile or test run was performed on this host (#412).** The CI status of `gate100` and the
   parity gate is the evidence, not a local `cargo test`.
