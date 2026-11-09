# Provenance — dynmem — one slow judgement must not evict the warm judge child (#514)

**Jack's own defect, reproduced by J1 in this lane.** Nothing here is ported or observed from the
reference CLI: the judge child is operator-authored (#224). J1 recorded the cascade on the installed
in-process child (`jack-hunch` → `python3 …/lib/jack/hunch.pyz`): a single slow judgement returned
`Err(())` from `ChildHandle::exchange`, `LibraryTransport::judge` dropped the handle (killing the
child), and every later site — thread judge, sufficiency judge, auto-dispatch, the stop gate —
spawned cold inside its own judgement budget. The debug sink showed a fresh `[hunch] spawn` before
each `verdict: FAILED (timeout/desync …)`, then healthy verdicts once the child stayed warm; the
blocked turn was `stop-gate: axis=U decision=unavailable`. The reported cold start was **3.4 s
idle**, longer under load, against a 20 s `DEFAULT_JUDGE_TIMEOUT_MS` that covered spawn + exchange
together. **Compiled and tested in CI only — this host never compiles or runs `cargo test`.**

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-09 | **PRIMARY: a timeout keeps the child; only a desync drops it.** `ChildHandle::exchange` now matches replies by JSON-RPC `id` in a loop, discarding a late reply to an earlier timed-out request, so a slow model does not become a desync. `judge` keeps the handle on `ExchangeFailure::Timeout` (a late reply is matched away) and drops it only after `MAX_CONSECUTIVE_TIMEOUTS = 2` in a row (a wedge bound, so requests cannot accumulate until the child's stdin pipe fills). An IO error, EOF, malformed line, or uncorrelated reply is `ExchangeFailure::Desync` and still drops the child. | J1's cascade above; in-tree by `judge_child::tests::a_slow_judgement_times_out_without_evicting_the_child` (slow first reply → timeout, then the SAME child answers; spawn log stays at 1) and `…::a_timeout_is_fail_open_and_drops_the_child` (first timeout keeps, second consecutive timeout drops, the call after respawns once). | — (defect fix, not a reference observation) | `crates/jack-dynmem/src/judge_child.rs` |
| 2026-11-09 | **The cold-start budget is separate from the judgement budget.** A child that has not yet answered gets its own `DEFAULT_SPAWN_TIMEOUT_MS`, capped by the caller's judgement budget (`min(spawn, judgement)`) so a cold call never overruns the caller's ceiling; a warm child gets exactly `timeout_ms`. Exceeding it is recorded via `spawn_failure()` and written LOUDLY to the debug sink as `cold start: no first answer within N ms (spawn budget X ms, judgement Y ms)`, distinct from a slow judgement; the child is kept. A spawn that fails at `exec` is likewise recorded (`spawn: …`) and written as `spawn: failed: …`. Do not raise the 20 s judgement timeout — the defect is the shared window, not its size. | In-tree by `judge_child::tests::a_cold_start_is_bounded_separately_and_fails_loudly` (spawn bound 50 ms cuts a never-answering child inside a 5 s judgement budget; cause names both numbers; sink carries the line; child kept) and `…::a_fast_none_names_the_spawn_cause` (the EACCES spawn failure is both recorded and on the sink). | — | `crates/jack-dynmem/src/judge_child.rs` |
| 2026-11-09 | **The spawn line names the transport actually in effect.** `transport_mode` no longer returns `cfg.mode` (which defaults to `http`): it applies the same policy as `thread_judge::effective_mode` — an explicit mode wins; otherwise an available provision selects the in-process `library` child. The installed case therefore logs `transport=library`, not `transport=http`. | J1 reports the wrong word on the installed child, and it sent the investigation at the HTTP judge service first; in-tree by `judge_child::tests::the_spawn_line_names_the_effective_transport` (`mode_explicit=false`, `cfg.mode=Http`, provision installed → sink says `library`, never `http`). | — | `crates/jack-dynmem/src/judge_child.rs` |

**Unmeasured here.** The 3.4 s cold start is J1's measurement on the lane's box, not re-measured in
this MR; the fix bounds and separates the budgets, it does not claim a new cold-start value. The
pre-existing #275 ceiling contract (`ANSWER_CEILING_MS = 120_000`) is unchanged, so a loaded runner
still delays rather than fails the happy-path tests; the new cold-start tests use a small
`with_spawn_timeout_ms` seam so they measure the budget boundary, not the runner.
