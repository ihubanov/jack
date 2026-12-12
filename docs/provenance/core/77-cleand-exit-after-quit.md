Capture for issue #77's follow-up (#190): the doubled Ctrl-C redded `feature-tui` once the branch sat
on main. Established from the panic and the exit value, plus the two seams in the loop; no reference
source was read.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **The failure is exit 1, not 130** — so the run did NOT die of the re-raised signal, it returned an ordinary `ExitCode::from(1)` from the interactive driver. 130 is what a re-raised SIGINT produces; 1 is what `interactive_exit_code(Some(_))` produces. | the panic the supervisor pasted: `left: Some(1) right: Some(0)` at `tui_pty.rs:14080` | `docs/spec/core/exit-cause.md` | — |
| 2026-12-12 | **The gate passes alone and reds in the suite**, so the trigger is timing: it needs the turn to still be STREAMING when the second Ctrl-C lands. The gate sends both presses back to back (`Session::quit`), and run alone the turn had already ended. | 5/5 `ok` before the merge (`finished in 0.60-0.62s`), red in the supervisor's `feature-tui` run; same tree, same command shape | `docs/spec/core/exit-cause.md` | — |
| 2026-12-12 | **The double Ctrl-C is decoded by the key reader**, which sends `InputEvent::Quit` and then `break`s — dropping its sender. The `Quit` is one event; the channel closing is a separate, later fact. | the `ComposerKey::InterruptExit` arm: `let _ = tx.send(InputEvent::Quit); break;` | `docs/spec/core/exit-cause.md` | — |
| 2026-12-12 | **The turn arm swallows that `Quit`.** `Some(InputEvent::Interrupt) \| Some(InputEvent::Quit) \| None` share one arm, so a quit arriving mid-turn ends only the TURN (`break None`) and never sets `failed` — correct on its own, and the exact pairing that makes the later closed channel look new. | the shared arm and its `break None`, which returns to the idle pass rather than the session end | `docs/spec/core/exit-cause.md` | — |
| 2026-12-12 | **The idle pass then reads the now-closed channel and invents a dead reader.** Its `None => (dead_input(), false)` synthesises `InputEvent::Fatal`, whose arm sets `failed = Some(reason)` and exits 1 — so a deliberate quit is reported as an input failure. | the idle-pass `select!` arm plus the `Fatal` arm's `failed = Some(reason)` | `docs/spec/core/exit-cause.md` | — |

**Jack side (#77 / #190).** The invariant this slice adds:

| Date | Behavior | Established by (Jack implementation) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **A closed input channel that follows the human's own `Quit` is the consequence of that quit, not a failure.** A `quitting` latch is set in the turn arm on `Quit`, and the idle pass turns a closed channel into `InputEvent::Quit` while it is set instead of `dead_input()`. The cause is still recorded (the `Quit` arm records `stdin-eof`); only the STATUS is restored to 0. | `tui_pty::gate87_…`, green under full-suite load | `docs/spec/core/exit-cause.md` | — |
| 2026-12-12 | **A `Fatal` after the latch is still a failure.** The latch is set only by `Quit`; a reader that dies without one leaves `failed` set, which is #329's contract and what `gate86`-style gates assert. | the `None if quitting` guard leaves the plain `None` arm intact | `docs/spec/core/exit-cause.md` | — |

**Shape of the gate (#77).** Which press ORDER can reach the nested `select!` at all — measured on
the Jetson against a mutant with the `None if quitting` guard deleted, so a green means the gate
would not have caught the bug:

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **A back-to-back press pair does NOT reach the bug** — it passes with the fix removed (0.41s, 0.39s: two separate shapes). The first press is taken by the TURN select, which returns the pass straight to idle; the second press's `Quit` is then delivered to the IDLE arm, which ends the session cleanly either way. | fix-removed mutant green twice, `gate166` alone, `test result: ok. 1 passed` | `docs/spec/core/exit-cause.md` | — |
| 2026-12-12 | **Press one must be consumed strictly IDLE, receipted by the `Press Ctrl-C again to exit` hint**, for press two's `Quit` to be the thing the turn arm reads. Only then does the closed channel land on the altered `None if quitting` arm. | same gate with press one asserted on the hint: fix-removed mutant `left: Some(1) right: Some(0)`, `test result: FAILED`; hint visible in the failure's raw tail | `docs/spec/core/exit-cause.md` | — |
| 2026-12-12 | **Re-proven on main after #190 merged (squash `677be3b51`), where the branch now carries only the gate.** Same outcome on that base: guard removed → `FAILED`, `left: Some(1) right: Some(0)`, 0.51s; guard present → `ok`, 0.49s. | the pair re-run on the main-based tree and on a copy with the `None if quitting` arm deleted | `docs/spec/core/exit-cause.md` | `crates/jack-cli/tests/tui_pty.rs` gate166 |
