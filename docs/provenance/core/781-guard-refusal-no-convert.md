# Provenance — core / a guard-REFUSED wait must not be converted (#781)

**Jack's own design, not a reference observation.** The observation is a live fleet transcript; the
fix has no reference counterpart.

## The observation

A turn whose Bash poll loop is refused by a `PreToolUse` guard **before it runs**. The guard's
refusal is the whole outcome — nothing executed, so there is no wait to hand to a watcher — but
wait-convert fired on the command shape anyway, armed a watcher and ended the turn around a command
that did nothing. The operator's turn ended with nothing to wait for.

## Where it went wrong, from the code

`crates/jack-core/src/agent.rs` decided the conversion from `to_convert`, the `NapAction::Convert`
the poll nudge returned from **the command text alone**
(`crates/jack-core/src/poll_nudge.rs`, `observe`). It never asked whether the call had actually
run. A refused call and an executed-and-failed call are the same shape to that decision, so the
`hook-deny` path — which returns early with `is_error: true` before dispatch — reached the same
convert arm as a real foreground wait.

The class that distinguishes them was already typed at the seam that knows it
(`ToolOutput`/`stamped`: `hook-deny:<name>` from the `PreToolUse` gate, the permission engine, a
fence), but the convert arm read only `floor_refused` — the *floor's* denial, which is the one case
that must keep converting, because there the floor judged the **command** and ended the wait for it.
The class was computed for the `failure=` debug field and then discarded.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-22 | **A call a GUARD refused is not converted.** The call's failure class is computed once (`stamped`, else `classify_result`) and the convert arm skips when it is a refusal (`crate::reasoning::is_refusal_tag`) and the floor did not deny. Convert is off only for the refusal classes — `hook-deny:<name>`, the permission engine, a fence — all of which mean "this never started", so the turn stays alive and the model reacts to the guard's own reason. The floor's denial types `other` and keeps converting, so a real refused-for-you poll loop still ends the turn. A non-refusal failure (a real error) also still converts: the command did run. | A `PreToolUse` guard refusing a `sleep` loop, driven through `run_with` with a `DenyingGate` observer on the issue's transcript shape: before the fix the run ended `Waiting` with a watcher armed; after it the turn continues and the next round runs. `a_slow…` guards are not involved | `docs/spec/perm/permission-model.md` §3.3 | `wait_convert_does_not_end_the_turn_on_a_guard_refusal` in `crates/jack-core/src/agent.rs` |

**Not claimed.** The guard is still consulted on the command text; only the *conversion* consults
what happened to the call. A guard that fires on a call which then also runs is unaffected — it
cannot, a `PreToolUse` deny is by definition before dispatch.

