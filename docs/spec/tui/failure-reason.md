# Spec: a failed turn says why — the cause replaces the verdict word (#295/U3)

**Area:** `area::tui` · **Issue:** #295 (row U3) · **Status:** Jack design, witnessed by renderer
tests, an emitting-side test, a real-pty gate and a committed 160×40 capture (no reference observation
for this row)
**Observed build:** — none. The reference's shape (`API Error: 504 …`) is the issue's own report
(#295 U3); the reference CLI was not launched to pin this row, so every string below is Jack's own.
**Anchor:** every `path:line` is declared at **`278dcbdb`** (`origin/main` when this page was written).
**Companion pages:** `statusline.md` (the row this cause lands on), `answer-block.md` (the `[jack]`
header an interrupted turn's cause replaces).

> Clean-room reference material. No reference source was read and no reference binary was run; every
> claim below is an observation of Jack's own renderer, its own tests, or a recorded pty grid.

---

## 1. The defect this row removes

A turn that did not end normally used to draw the bare word `failed` on the status row — a verdict,
naming nothing the operator could act on. A gateway `504`, a spent tool budget and a verification-gate
block were indistinguishable on screen. The row's whole claim is that **the cause replaces the word**
rather than sitting beside it: a turn carrying a reason can never draw the bare `failed`.

## 2. Where the sentence comes from

The cause is a plain-English sentence produced by `TurnOutcome::failure_detail`
(`crates/jack-core/src/stop.rs:60`) and carried to the renderer on `UiEvent::TurnFinished.detail`.

`failure_detail` returns `None` for `EndTurn` and `Aborted` (`:61`) — a clean end and a user cancel
keep their own labels, and **no sentence is invented for them**. For every other outcome it states the
cause:

| outcome | sentence |
|---|---|
| `MaxTurns` | `stopped after {turns} turns (turn limit reached)` |
| `StopCondition` | the condition's `plain_english()` |
| `StopGatePrevented` | `the turn was ended by the verification gate (it blocked the turn twice)` |
| `BudgetExhausted` | `the verification run spent its tool budget; anything it did not check is unverified` |

The provider arm is the one that had been dropping it: `provider_failure_finished`
(`crates/jack-cli/src/interactive.rs:3330`) now emits `detail: Some(detail)` (reached at `:3018`).
Before the fix it emitted `detail: None`, which is exactly the dogfood defect this row measured.

## 3. How the renderer resolves the label

The status-row handler resolves the label **cause first**, fallback second
(`crates/jack-tui/src/tui.rs:6991-6995`):

```
let label = detail.clone()
    .or_else(|| stop_reason.footer().map(str::to_string))
    .unwrap_or_default();
self.set_status(label);
```

The fallback is `StopReason::footer()`, whose `Error` arm is the generic `failed`
(`crates/jack-tui/src/lib.rs:136`) — reachable only when `detail` is absent. Both are plain English:
the wire spelling (`end_turn`, `tool_use`) is never drawn (#145), and a normal end renders an empty
line. `set_status` is a plain store (`tui.rs:4058`), read once per draw (`:4189`), so the cause is a
static label rather than a per-frame recomputation.

## 4. The same discipline, one layer out

A failed **child**'s header resolves its own cause: `Some(false)` → `agent.fail_detail.as_deref()
.unwrap_or("failed")` (`tui.rs:3791`), with the captured reason stored at `:6943`. A healthy or
still-running child's header is byte-identical to before, so the row adds a reason without changing
what a working child looks like.

## 5. What is graded, and where

- `crates/jack-tui/src/tui.rs::tests::the_failure_detail_reaches_the_status_row` (`:10004`) — the
  cause reaches the drawn grid **and** the bare `failed` is asserted **absent** (`WITNESS #290 A`).
  The absence half is what makes this a test rather than a tautology.
- `crates/jack-tui/src/tui.rs::tests::a_failed_childs_reason_reaches_its_header` (`:9944`) — both
  halves: the reason drawn when captured, the old `failed` byte-identical when not
  (`WITNESS #295 U3 (child)`).
- `crates/jack-cli/src/interactive.rs::tests::a_provider_failure_carries_its_reason_as_the_turn_detail`
  (`:5355`) — the emitting side, so the `detail: None` regression cannot come back unnoticed.
- `crates/jack-cli/tests/tui_pty.rs::gate58_a_gateway_504_names_its_reason_in_the_status_row`
  (`:5012`) — drives the shipped binary against a real 504, rejects the bare-`failed` fallback and
  asserts the status-row **template** rather than re-typing jack-core's retry count.

Through the harness: `conformance/fixtures/tui/capture-160x40-u3-fault/008-main-g6789801c/`
(pipeline 10230, job 242955, main `6789801c`) is a committed 160×40 grid of a failed turn, recorded
through `--mock-fault 400`, whose manifest records `"mock_fault": "400"`. The axis refuses every model
call with a **non-transient** 400 — non-transient on purpose, since `is_transient_error` retries
502/503/504 and a retried status would put the retry ladder's attempt count into every grid. The
manifest field is what makes `--diff` refuse to pair a failed-turn capture with a successful one.

## 6. Non-coverage

1. **The exact wording of a particular provider error is not pinned here.** That template belongs to
   the provider arm and to the core's retry budget (`TRANSIENT_ATTEMPTS`), deliberately not re-typed
   in this page or in its gate.
2. **How a failed turn's tool activity is drawn is out of scope** — that is #319/#293's subject.
3. **The grid cannot carry the row's colour.** A pty grid is monochrome, so the cause's tone is graded
   at the renderer seam.
4. **No compile or test run was performed on this host (#412).** The CI status of `gate58` and the
   `u3-fault` chain is the evidence, not a local `cargo test`.
