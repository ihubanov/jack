# Provenance — core — #480 / #435: one cancellation signal for a turn and its helpers

**Provenance class: `ours` — Jack's own design; no reference behaviour is reproduced.** The
reference CLI's interrupt path was never captured as an observable fixture for a *cycling* turn or
for a helper wedged inside a model request, so nothing here is parity. The sources are the live
field reports — GitLab #435 note 24978 (12:07Z rescue: a ~59-minute turn cycling model requests and
short tool calls ignored both `Esc` and `Ctrl-C`; only `SIGTERM` stopped the process) and #480
(rescue #2: the lead waited on helpers whose per-helper tool counts had frozen, `Ctrl-K` did not
stop them, and the teammate stall notice never fired) — plus the design rule they imply.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A cancel reaches the turn loop, and the lead and its children share one signal (#480 / #435).** One `CancelToken` (the same type the registry mints per spawn) is now a **per-run parameter**: `Agent::run_with_cancel` passes it into `run_with_inner`, which checks it synchronously at the top of every round and after every model call, and also races it against the call (`model_call_or_cancel`) and a running tool call (#371); a token that fires ends the run `Aborted` with the transcript it already holds, via `aborted_result`. The interactive driver mints a per-turn token and hands it to `run_with_cancel`, so `Esc`/`Ctrl-C` stop a turn cycling model and tool calls promptly. A driver-side `select!` race was **not** sufficient — the measured failure: the lead's model-call count rose from 32 to 80 after the cancelled-turn marker, because the live transport's send/read blocks the loop thread and starves the select arm. `Ctrl-K` still cancels every live child through the registry, and a child's token is now checked after a model call returns, so a stop that lands during a call is honoured the moment it completes. **Not observed:** any reference interrupt/cancel shape for either the cycling-turn or the wedged-helper case. | The pty gates in `crates/jack-cli/tests/tui_pty.rs`: `accept_435_esc_stops_a_turn_cycling_model_and_tool_calls` asserts the lead's model-call count **stops** after `Esc` (the count growing is the pre-fix abandonment); `accept_480_ctrl_k_stops_a_cycling_foreground_helper` blocks the lead on a foreground child that keeps cycling model/tool calls and asserts `Ctrl-K` releases the lead to its second request and that the child's model-call count **stops** (wire-level: the Agent tool result renders in a collapsed row, so its text is not asserted from the grid). Driven through the shipped binary against a scripted gateway, so the seam measured is the wire, not a unit stub. | — (no reference behaviour reproduced; Jack design) | `conformance/fixtures/agents/tools-agents.json` (unrelated Agent schema only) |
| 2026-10-30 | **A stale progress clock no longer hides a live helper, and a cancel is not reported as a stall (#480).** A foreground spawn now builds `TaskProgress` and hands it to `ChildToolObserver` — the background dispatcher already did — so a live foreground child stamps `note_activity`/`add_usage` and, at loop end, `turn_settled`; before this its registry row's tool and token counts froze while it worked and the stall predicate read that silence as progress. `TaskRegistry::mark_stalled` now skips a child whose cancellation token has fired, so the window between the stop chord and the child observing it is not named "no progress"; a finished child is already skipped by terminal status. **Not observed:** any reference stall-notice text or policy. | Unit gate `tasks::tests::a_cancelled_child_is_not_reported_as_stalled` (with a non-cancelled control child proving the predicate is not vacuous); the pty gates `accept_480_stall_notice_fires_for_a_stuck_foreground_helper` (notice fires for a foreground helper silent past its budget) and `accept_480_a_cancelled_helper_is_not_reported_as_stalled` (no notice for a helper cancelled before it). | — (no reference behaviour reproduced; Jack design) | — |

**Declared divergence / non-coverage.** This is not parity, and it is deliberately narrow. (1) The
live transport is **synchronous**: its send/read blocks the loop thread, so a request that has not
returned a byte has no cancellation point until it does. The cancellation points this slice adds are
synchronous (round top, after a model call) plus an async race for transports that yield; a wholly
wedged request stays bounded by the existing #372 idle-stream budget, not shortened here. That is why
the Ctrl-K pty row uses a *cycling* helper: a held-before-headers fixture is not interruptible and
asserting otherwise would be a false claim. (2) The between-attempt retry sleep (a plain thread
sleep, #297) is not checked either; a cancel during that backoff is observed after it. (3) The token
is the same type and the same checks for the lead and its children, but it is per **run**: the lead
passes its per-turn token, a child its spawn token. A lead cancel reaches its foreground children
through the registry; a child cancel does not cancel the lead. (4) **#371's Esc row changed its
witness, not its rule.** `accept_371_esc_stops_a_running_foreground_agent` used to prove the child
stopped by waiting for the lead's *second* model request. That only happened because the abandoned
turn thread kept running after the driver returned to the composer — it encoded the very defect #435
fixes. Under the new contract `Esc` ends the turn, so the row now measures the child's shell pid
(gone) plus the committed cancelled-turn marker, the witness GATE 83 already uses.
