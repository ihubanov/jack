# 617 — gate117 raced the panel title: it snapshotted a frame instead of waiting for the taught key

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.**

## Observation

`gate117_a_live_monitor_is_listed_and_stoppable_from_the_background_surface` asserted the background
panel's title with a single unwaited snapshot:

```rust
let title_squashed = squashed(&sess);
assert!(title_squashed.contains("^Xtostop"), …);
```

Every other assertion in the same gate waits (`sess.wait_until`) — for the footer indicator, for the
panel to open, for the row to go, for the panel to close. This one alone read whatever frame was on
screen at that instant. `ctrl+b` makes the panel *exist* before its title is finished: the title is
rebuilt on each draw from `rows.len()` and the live keymap (`crates/jack-tui/src/tui.rs`, the
`Block::default()…title(...)` site, whose `moves`/`stops` halves come from
`keymap.composer_binding(ComposerKey::StopBackgroundRow)`). So the frame caught in between carries a
painted panel and its row, but not the completed title, and the `^X to stop` suffix is simply not in
it yet.

The failure signature is a race, not a regression: public main passed the gate at 00:08Z, 00:43Z and
01:13Z, then failed it at 01:43Z on `c910f05c0` — and the gate also failed on branches that never
touch the panel (#136, #146). A deterministic break in the title builder could not pass three runs and
then fail, and could not reproduce across unrelated diffs.

Same class as gate160's nick row: wait on the condition, never on one frame's copy of it.

## The fix

The snapshot becomes `sess.wait_until(|s| squashed(s).contains("^Xtostop"))`, with the assertion
message kept intact (it is unchanged text, still naming `#617` and T-50). The wait is on the condition
the gate exists to prove — the panel teaching the *live* binding — so a genuine regression (a builder
that stops emitting the hint, or one that hard-codes a dead chord under a rebind) still fails after
the wait times out. Only the race is removed; the claim is not weakened.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-11 | The assertion was the only unwaited one in gate117; its neighbours all use `wait_until` | gate117 body | `crates/jack-cli/tests/tui_pty.rs` | read of the gate top to bottom |
| 2026-12-11 | The title is rebuilt per frame from `rows.len()` plus live keymap bindings, so it can lag the panel it titles | the `Block::default().borders(...).title(format!("background tasks · {}{moves}{stops}{close}"…))` site | `crates/jack-tui/src/tui.rs` | read of the title construction and both `composer_binding` lookups feeding `moves`/`stops` |
| 2026-12-11 | Main passed the gate at 00:08Z/00:43Z/01:13Z and failed at 01:43Z, and it failed on branches that do not touch the panel | public main pr-gate runs, and the runs for #136/#146 | — | run conclusions and the failing line `tui_pty.rs:16795` (`the panel does not name its stop key`) |
| 2026-12-11 | On main, `tui_pty.rs:16795` is the `assert!(` line of this gate, so the reported coordinate names the assertion itself and has to survive the fix | `git show gh/main:crates/jack-cli/tests/tui_pty.rs` line 16795 vs the branch | `crates/jack-cli/tests/tui_pty.rs` | printed line 16795 from both revisions: main reads `assert!(`, the first draft read an added comment line |
| 2026-12-11 | With the expectation deliberately crippled to `^Qtostop`, the waited assert fires AT that line and burns the full wait (~60.6 s) before answering false, which a snapshot could not do | Jetson run of the branch test, `--exact <full name>` | `crates/jack-cli/tests/tui_pty.rs` | panic at `tui_pty.rs:16803` with the gate's own message and a 60.58 s duration; after the coordinate fix the same site is 16795 |
