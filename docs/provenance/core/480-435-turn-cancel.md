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
| 2026-10-30 | **A cancel reaches an in-flight model request, and the lead and its children share one signal (#480 / #435).** One `CancelToken` (the same type the registry mints per spawn) is now raced against every model call in the child loop (`Agent::model_call_or_cancel`, wrapping the primary, fallback and lost-streamed-call request sites); a token that fires first ends the run `Aborted` with the transcript it already holds, via `aborted_result`. The interactive driver mints a per-turn token and races the **whole** `Agent::run_with` future against it, so `Esc`/`Ctrl-C` drops a turn inside a model request and not only at the next loop boundary — the turn thread no longer keeps issuing requests after the driver commits the cancelled-turn marker. `Ctrl-K` still cancels every live child through the registry; a foreground child's token now also reaches a model call. **Not observed:** any reference interrupt/cancel shape for either the cycling-turn or the wedged-helper case. | The pty gates in `crates/jack-cli/tests/tui_pty.rs`: `accept_435_esc_stops_a_turn_cycling_model_and_tool_calls` asserts the lead's model-call count **stops** after `Esc` (the count growing is the pre-fix abandonment); `accept_480_ctrl_k_stops_a_helper_stuck_in_a_model_call` holds a foreground child inside a model request and asserts `Ctrl-K` releases the lead to its second request and that the child is reported cancelled. Driven through the shipped binary against a scripted gateway, so the seam measured is the wire, not a unit stub. | — (no reference behaviour reproduced; Jack design) | `conformance/fixtures/agents/tools-agents.json` (unrelated Agent schema only) |
| 2026-10-30 | **A stale progress clock no longer hides a live helper, and a cancel is not reported as a stall (#480).** A foreground spawn now builds `TaskProgress` and hands it to `ChildToolObserver` — the background dispatcher already did — so a live foreground child stamps `note_activity`/`add_usage` and, at loop end, `turn_settled`; before this its registry row's tool and token counts froze while it worked and the stall predicate read that silence as progress. `TaskRegistry::mark_stalled` now skips a child whose cancellation token has fired, so the window between the stop chord and the child observing it is not named "no progress"; a finished child is already skipped by terminal status. **Not observed:** any reference stall-notice text or policy. | Unit gate `tasks::tests::a_cancelled_child_is_not_reported_as_stalled` (with a non-cancelled control child proving the predicate is not vacuous); the pty gate `accept_480_stall_notice_fires_and_cancel_suppresses_it` asserts the notice fires for a foreground helper held past its budget and does **not** fire for a helper cancelled before it. | — (no reference behaviour reproduced; Jack design) | — |

**Declared divergence / non-coverage.** This is not parity, and it is deliberately narrow. (1) The
model-call race is cooperative: a `stream_attempt` call that blocks **inside** its synchronous
transport send is still not interruptible — the fix covers a request from its first poll onward, and
an entirely wedged send keeps its existing #372 idle-stream bound. (2) The between-attempt retry
sleep (a plain thread sleep, #297) is not raced either; a cancel during that backoff is observed
after it. (3) The lead races the whole turn future, the children race the model and tool calls —
same `CancelToken`, but not literally one call frame; the signal and the interrupt semantics are
shared, and a cancel of the lead's turn still reaches its foreground children through the registry.
(4) **#371's Esc row changed its witness, not its rule.** `accept_371_esc_stops_a_running_foreground_agent`
used to prove the child stopped by waiting for the lead's *second* model request. That only happened
because the abandoned turn thread kept running after the driver returned to the composer — it encoded
the very defect #435 fixes. Under the new contract `Esc` ends the turn, so the row now measures the
child's shell pid (gone) plus the committed cancelled-turn marker, the witness GATE 83 already uses.
