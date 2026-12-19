# #574: the plan gates wrote outside the session workspace, so #381's gate intervened

## Observed

Two `tui_pty` gates went red in the public pr-gate `feature-tui` job (`test result: FAILED. 247
passed; 2 failed; 1 ignored`):

- `gate49_plan_exit_previews_the_plan_and_approval_unlocks_the_write` (`#263`) — panicked waiting
  for `PLANPROBE_TURN_DONE` after the plan was approved.
- `gate81_entering_plan_mode_mid_session_makes_the_session_read_only` (`#431`) — panicked waiting
  for `ENTERPLAN_TURN_DONE` after the plan was approved.

The captured screen in both showed the plan-exit dialog rendered and approved, the pre-approval
`Write` refused with `Write is not permitted in plan mode (read-only until the plan is approved).`,
and then a **second** permission dialog still open on the post-approval `Write`
(`Do you want to create planprobe.txt?` / `Do you want to create enterplan-unlocked.txt?`), which
the gate never answers — so the turn hung to the 60 s deadline.

## Why that is the failure, not a coincidence

No product bug: `#381` added `WriteScopeEngine` inside `UiEngine` in the interactive chain
(`crates/jack-cli/src/interactive.rs`), and it asks before any `Write` whose target is outside the
session's workspace. Both gates derive their target from `temp_home()` — the scratch **config**
dir, passed as `JACK_CONFIG_DIR`/`HOME` — while `Session::start_full(..., dir = None)` leaves the
child's cwd (the session `workspace_root`) at the test binary's cwd. The target was therefore
out-of-root, the gate correctly escalated it, and the plan-approval latch under test was never
given a chance to be the only variable.

The latch itself is intact: `WriteScopeEngine`, `UiEngine` and `ModeGatedEngine` all forward
`note_permission_answer`.

## Fix

`crates/jack-cli/tests/tui_pty.rs`: gate49 and gate81 each get a `scratch_home(...)` work dir, write
their target **inside** it, and pass `Some(&work)` as the harness `dir` so the child's cwd is that
workspace. Assertions unchanged — the pre-approval `Write` must still be absent at the filesystem,
and the post-approval `Write` must still land the exact content. Precedent for a gate that roots its
own session at a work dir: `tui_pty.rs:21120`.

## Verified

Jetson (`CARGO_TARGET_DIR=/home/sniffski/Documents/jack-fleet-targets/target-jack574-tui`,
`one-at-a-time`, `cargo test -p jack-cli --features tui --test tui_pty -- --exact <name> --nocapture`):

- RED before the fix: gate49 `test result: FAILED. 0 passed; 1 failed; ... finished in 61.97s`
  (panic at `tui_pty.rs:7023:5`); gate81 `FAILED. 0 passed; 1 failed; ... finished in 60.58s`
  (panic at `tui_pty.rs:13768:5`).
- GREEN after the fix: gate49 `test result: ok. 1 passed; 0 failed; ... finished in 2.06s`;
  gate81 `test result: ok. 1 passed; 0 failed; ... finished in 0.69s`.
- Sibling plan gates re-checked, all `ok`: gate50, gate51, gate214.

## Generalised lesson

When a gate measures one policy gate (plan approval), the fixture's working dir must satisfy every
other gate in the chain — a scratch config dir is not a workspace, and a target placed there is
out-of-root by construction.
