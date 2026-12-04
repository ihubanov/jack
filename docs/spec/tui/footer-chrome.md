# Spec: the bottom chrome names the mode and the interrupt key (#295/U4)

**Area:** `area::tui` · **Issue:** #295 (row U4), #767 (the settled-turn lead) · **Status:** Jack design, witnessed by a renderer
test, a CI footer check over a committed 160×40 grid, and five executed pty gates
**Observed build:** — none. The reference CLI was not launched for this row; every claim is an
observation of Jack's own renderer, its tests, or a recorded grid.
**Anchor:** every `path:line` is declared at **`0df9cb79`** (`origin/main` when this page was written).
**Companion pages:** `live-status.md` (the in-flight row this chrome sits under),
`status-panel.md` (the `/status` surface, which is *not* this footer).

> Clean-room reference material. No reference source was read and no reference binary was run.

---

## 1. The mode is named in words, not as a wire token

The composer's right-aligned mode chip reads **`default permissions`** / **`bypass permissions`**
(`crates/jack-tui/src/keymap.rs:602-603`, `PermMode::label`). It used to read the bare `default` /
`bypass` — a token that named nothing a reader could act on. The renderer's own initial value is the
worded label (`crates/jack-tui/src/tui.rs:1221`), so a session that never touches the mode still
opens on the worded chip.

## 2. The hint names the live key, so the chip is actionable

The idle hint row names the **live mode-cycle key** — `shift+⇥ mode` by default — derived from the
keymap table (T-50) via `composer_hints` (`keymap.rs:951`), whose `{} mode` arm is at `:978` and whose
`CycleMode` binding is `:512`. Because it is derived rather than spelled, **a rebind is advertised
under its new name and an unbind drops the hint** — the dead-key ban (#145/T-50) is obeyed rather
than dodged.

Three companion hints follow the same rule and each is suppressed when it would open nothing
(`tui.rs:4945-4969`):

| hint | drawn when |
|---|---|
| `{key} tasks` | `task_count() > 0` |
| `{key} bg` | `background_task_count() > 0` |
| `{key} mode` | a mode-cycle key is bound |

A session with an empty task list and nothing detached renders **exactly** the footer it rendered
before, which is what keeps every pinned idle frame byte-identical.

## 3. The idle row says the turn ended

A settled turn whose last words were *"Next is the health check"* left the idle row **byte-identical**
to one that had finished its work, so an operator reading the screen saw a session that looked done
when it had stopped mid-plan (#767). The idle row now **leads** with `waiting for you`
(`status.rs:332`, drawn in `Row::segments` at `:580`), ahead of the key hints — it is state, and the
hints are what the sentence is *about* once the operator knows the turn ended.

The flag is `Row::waiting_for_you` (`:452`), set from the renderer's `waiting_for_you` mutex: `true`
when `TurnFinished` settles a turn (`tui.rs:8723`), cleared the instant `TurnStarted` runs (`:8279`) —
so it can never outlive the state it names. It is read in the same frame snapshot as the working row
(`:5080`), so the row and the flag that qualifies it are never one frame apart.

Because the lead is drawn on the row that also carries the counts and hints, it is part of the width
the hint match reserves (`:6031`), on both the measured and the drawn row — reserving only the counts
would push the hint text under the lead and clip exactly the hints the row exists to show.

Two narrowings keep every pinned idle frame honest: the lead draws **only** on a settled idle row, so
an ordinary session's footer is unchanged, and the builder is a no-op on the working row, where there
is nothing to wait for.

## 4. The footer carries the mode when the composer cannot

When the composer had no room to draw its badge, the footer names the mode instead — the one row that
can always spare the words. It is pushed as a **chip** rather than appended as copy, so `fit_footer`
(`tui.rs:5323`) protects it from clipping: the mode is state, the hints are optional copy
(`:4975-4978`). In the ordinary case (badge drawn) this adds nothing.

The monitor and detached-child counts are appended to this same row after the hint match, so the
hints must leave room for them. Their width is measured from the row that actually carries them —
built with empty hints — rather than re-spelled at the call site, so the two can never drift
(`:4982-4993`).

## 5. The busy row names the interrupt key

While a turn is in flight the status row appends the **live interrupt key** (`esc to interrupt`),
derived from the same keymap table (`status.rs:590-595`). The hint sits **outside** the
`live`/`is_stalled` branch, so a hung turn keeps advertising the key: the wait is a wait for
**arrival**, not for speed.

## 6. The two counts are drawn now, and the clauses that said otherwise are withdrawn

`MonitorsChanged` carries the live monitor count (`crates/jack-cli/src/interactive.rs:1011`, consumed
at `tui.rs:7020`) and `BackgroundTasksChanged` the detached-child count (`:1394`, consumed at `:7025`).
`push_monitors` (`status.rs:604`) and `push_background_tasks` (`:618`) append them to **either** row as
` · N monitor(s)` and ` · N background task(s)` via `Row::with_monitors` / `with_background_tasks`
(`:465`, `:476`) — and **`0` draws nothing**, so an ordinary session's row stays byte-identical.

## 7. What is graded, and where

**Renderer seam:**
`crates/jack-tui/src/tui.rs::tests::footer_names_the_mode_and_the_interrupt_key` asserts all three
halves — the worded chip, the mode-cycle hint, and that the interrupt hint belongs to a running turn
only (asserted **absent** when idle, **present** after `TurnStarted`) — emitting
`WITNESS #295-U4`.

**The settled half, over a committed grid:**
`conformance/tools/tui_parity_gate.py::check_footer_names_mode` (`:1598`) judges the RAW rows of
`conformance/fixtures/tui/capture-160x40-u1/007-main-ga31ae1e4/` — the U1 reasoning chain, reused
deliberately rather than adding a capture chain. Two rows are exactly this claim: the composer row
ends `default permissions` and the idle hint row carries `shift+⇥ mode`. The check judges the
properties **independently** so each failure names its own cause (`:1449-1451`), and a chip reading
exactly the bare token is reported as **the defect U4 fixed**, not as an absent composer — the two
would send a reader to different places. `--self-test` exercises all three arms.

**At the pty seam**, because a settled capture cannot carry an in-flight row:

| gate | what it witnesses |
|---|---|
| `crates/jack-cli/tests/tui_pty.rs::gate21_a_hung_turn_is_interruptible_and_the_composer_keeps_accepting_input` (`:3802`) | a provably in-flight turn (mock gateway never answers) **requires** the live row to offer the interrupt key — `WITNESS #295/U4-busy`, the only *positive* assertion on that row in the suite |
| `accept_431_a_monitored_script_wakes_the_lead_while_it_is_still_running` | ` · 1 monitor` **while the watched script is still alive** |
| `gate100_ctrl_t_draws_the_models_task_list` | the idle footer names `^T tasks` after a `TodoWrite` turn |
| `accept_371_ctrl_k_stops_a_running_background_agents_shell` | ` · 1 background task` while a real detached child's shell is provably alive |
| `gate102_ctrl_b_opens_and_esc_closes_the_background_task_list` | `^B bg` on the idle row while that child is still alive — one needle proving both that a child is detached **and** that the turn settled |

## 8. Non-coverage

1. **The busy row is witnessed for the interrupt hint only via a hung turn.** No committed grid can
   carry an in-flight row, because every capture settles before snapshotting.
2. **The keymap *derivation* is not witnessed, only one binding.** Every capture and pty gate runs the
   shipped default keymap, so `shift+⇥ mode` and `esc to interrupt` prove the **default** hints draw.
   That a *rebind* is advertised under its new name, and that an *unbind* drops the hint, remain graded
   by the renderer units `hints_name_the_live_mode_cycle_key` (T-50) and
   `interrupt_hint_names_the_live_interrupt_key`.
3. **The `0`-draws-nothing half stays with the renderer unit.** Clearing a count is a terminal-event
   race a pty gate cannot pin without a fixed tick (#209).
4. **Colour is not carried.** A pty grid is monochrome, so the chip's styling is invisible here.
5. **No compile or test run was performed on this host (#412).** The named tests and gates are the
   specification; their CI status is the evidence.
