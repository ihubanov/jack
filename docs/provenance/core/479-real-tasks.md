# Provenance — core — #479 tasks are real work, and lifecycle noise stops

**Provenance class: `own design` (no reference source).** #479 is the operator's follow-up to
#436 (dogfood): the local task store had filled with auto-generated rows and real tasks never
reached `done`. Everything below is Jack's own code, its tests, and a measurement of the
operator's live store — there is no reference capture for a task store, and none is cited.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-04 | **A turn writes no task.** `MemoryCapture::turn_records` emits only its `Observation` turn-end record; the `MemoryKind::Task` "Multi-step turn completed: …" record is removed. `record_turn` therefore stores one record for a busy turn, and nothing from a turn reaches the local task store. | `a_multi_step_turn_writes_no_task_record` in `crates/jack-core/src/memory.rs` (tests module) asserts `stored == 1`, that the kinds are exactly `[Observation]`, and that no record is `MemoryKind::Task`; `memory_capture.rs::a_multi_step_turn_writes_an_observation_and_no_task` (integration, real `Agent` run) asserts the same end-to-end through a recording sink. **Measured in CI only** — this host never compiles. | `docs/spec/core/task-board.md` §4 | — |
| 2026-11-04 | **An objective pin writes no task.** `Agent::record_tier` still judges the turn, logs the pins, and writes the `per_turn` shadow capture, but no longer calls a task writer; #303 M4's `MemoryCapture::record_objective` (and its `recorded_objectives` dedupe field) are removed. The pin itself is unchanged and still reaches the dynmem tier. | `an_objective_pin_writes_no_task` in `crates/jack-core/tests/memory_capture.rs`: a real `ThreadState` + stub `ThreadJudge` pins the objective (and still pins a second judged turn), and the recording sink receives **zero** records and no `MemoryKind::Task`. **Measured in CI only** — this host never compiles. | `docs/spec/core/task-board.md` §4 | — |
| 2026-11-05 | **The production sink writes no task either.** The end-to-end seam — real `Agent` loop → `MemoryCapture` → the shipped `SageMemorySink` → `jack_tasks::LocalTaskStore` — is now covered: a two-model-call turn leaves the local board **empty**. Before !1130 the turn's `MemoryKind::Task` record reached the sink's task arm and created a `planned` row, so this witness would have failed. | `a_multi_step_turn_writes_no_task_to_the_local_store` in `crates/jack-cli/src/sage.rs` (tests module, `--features live-transport`): a scripted `StubProvider` asks for one `Read`, clears it, then answers; the test asserts `result.turns == 2` and `LocalTaskStore::list` returns no rows. Runs in the `msrv-floor` job (`cargo test -p jack-cli --features live-transport`). **Measured in CI only** — this host never compiles. | `docs/spec/core/task-board.md` §4 | — |
| 2026-11-04 | **The existing noise is retired by a reported status move.** `LocalTaskStore::retire_lifecycle_noise` moves still-open noise rows to `dropped` and returns their ids; `jack --retire-lifecycle-noise [--json]` prints them. It never deletes a row, never rewrites an already-`done`/`dropped` row, and a re-run returns an empty list. `is_lifecycle_noise` matches the two generated shapes by fixed prefix only. | `retiring_lifecycle_noise_moves_noise_to_dropped_and_keeps_real_tasks` and `lifecycle_noise_is_recognised_by_its_generated_prefix` in `crates/jack-tasks/src/lib.rs` (tests module): the first seeds both noise shapes plus a real task, a real task that *mentions* an objective, and an already-`done` noise row, then asserts the two open noise rows move to `dropped`, every other status is untouched, all five rows survive, and the second run moves nothing. `conformance/gates/task-board/check.py --no-delete crates/jack-tasks/src/lib.rs` is green, proving the change carries no delete verb. **Measured in CI only** — this host never compiles. | `docs/spec/core/task-board.md` §4 | — |

## The measurement that framed the issue

Read from the operator's live store (`~/.jack/tasks/local-tasks.json`, 2026-11-04) with a script,
never by copying the file into the conversation: **146 rows**, of which **74** began
`Multi-step turn completed` and **23** began `Objective:` — **97 auto-generated** against 49 real —
with statuses `planned` 115, `in_progress` 22, `done` 9. The mechanism was then read in source: both
writers emitted `MemoryKind::Task`, and `SageMemorySink::write` routes every such record into
`task_store().create(…)`, which hard-codes `task_status: "planned"` and is never advanced. That is
why real work never reached `done`: the real tasks were a minority of a store nobody could read.

## What this does NOT claim

`ops/ci-watch.py`-style CI wiring and `.gitlab-ci.yml` job definitions are Architect-owned; this
change adds no CI job. The tests above run under the crate's existing `cargo test`, which is
measured in CI only — **the local-build hook denies `cargo` on this host (#412)**, so no local run
is claimed here.
