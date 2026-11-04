# Provenance — agents — #441 the child progress bound

**Provenance class: `ours` — Jack's own design, no reference behaviour reproduced.** The reference
CLI's sub-agent execution round-trip was never captured (`docs/spec/agents/skills-subagents-teams.md`
§2.3/§4; the row below), so no reference lifetime/call/token bound, stop-reason string, or
partial-output shape is observed. The design source is `docs/AGENTIC_HARNESS_SPEC.md` §12.1 and
register item H-15 (`docs/harness-implementation-plan.md`), with gap `B13` recorded **ABSENT** at
`docs/harness-gap-analysis.md:55`. The incident numbers are the GitLab #441 report (2026-11-02,
`g209d2404`).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **A child that has not edited after a bounded effort is stopped and reports, and the lead sees it (#441, H-15 / B13).** Two judge-free hard caps are evaluated at every child tool-round boundary: wall-clock child lifetime ≥ 2700 s (45 min) and total tool calls ≥ 600, whichever boundary first holds trips. Both apply to every child, **including a read-only `Explore`/`Plan` child**, which the #373/#378 read budget deliberately exempts, and to non-read mutating loops (`git reset`/fast-forward) that the read counter neither counts nor resets. On trip the child gets exactly one **no-tools write-up turn**; the write-up (or the salvaged last substantive text) is returned with a **bracketed bound note appended** — `[child bound reached — child-bound:<axis> …; Treat the text above as PARTIAL findings…]` — so the lead can distinguish "stopped by a bound" (`is_error:false`, tagged) from "finished" (untagged) and "errored" (`is_error:true`). Operator overrides `JACK_CHILD_MAX_WALL_SECS` / `JACK_CHILD_MAX_TOOL_CALLS` keep a bad value from disarming the bound. On the #441 measurements (9408 s / 1094 calls ≈ 8.6 s per call) the **wall-clock cap trips first**, at ~2700 s ≈ call 314; the call cap alone would trip at 600 calls ≈ 5160 s, ~41 min later. **Not observed:** any reference bound, stop reason, or partial-output shape. | `docs/AGENTIC_HARNESS_SPEC.md` §12.1 (operator-authored target spec); register H-15; `docs/harness-gap-analysis.md:55` (B13 ABSENT); GitLab #441 incident measurements. Graded by the live (no longer `#[ignore]`d) `agents::tests::a_read_only_child_that_never_edits_is_stopped_by_the_child_bound` and, for the #459 shell-read shape, `agents::tests::a_child_reading_through_the_shell_is_stopped_by_the_child_bound`. The cap-parse rules are unit-tested through the pure `child_bound::caps_from` (default when unset, override honoured, garbage/zero/unparseable fall back to the default). | `docs/spec/agents/child-progress-bound.md` | `conformance/fixtures/agents/tools-agents.json` (nearest observable evidence: the `Agent` model-facing schema only — no bound parameter); gate tests in `crates/jack-core/src/agents.rs` |

**Declared divergence / non-coverage.** This is not parity: the reference's subagent execution was
never captured, so Jack's bound is its own. The page implements only the **judge-free half** of
`§12.1`; the judged suspicion triggers (failing-repeat streak, error flood; "stuck or narrowing
in?" at P ≥ 0.7) remain open in H-15 and cannot weaken the hard caps. A **live** progress/idle signal
to the lead while the child runs is out of this slice; §4 makes the stop visible at terminal. The
gate is now a live required test (the `#[ignore]` is gone), so the bound is proof-carrying in CI.
