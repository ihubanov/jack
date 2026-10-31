# Provenance — core — #390: the lead prompt routes Plan and verification

**Jack's own design; no reference behavior was observed.** `docs/AGENTIC_HARNESS_SPEC.md` §2 states
delegation and long-horizon planning as a required behaviour, not as prompt copy, and issue #390
measured the gap: across 193 Agent calls the lead dispatched **0 Plan** and **0 verification**. It
saw both types in the injected roster, but its operating discipline told it to plan by stopping and
to verify by running checks itself.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-31 | **The assembled lead prompt carries a delegation bullet (#390).** Plan becomes a judgement for a task whose shape is not yet settled — one Plan per task, and a repeat must name what is new since the first. Verification is cued at the moment a non-trivial change is about to be reported done: spawn it, let it execute checks rather than re-read the diff, resume it with the finding on FAIL, spot-check one of its commands on PASS, and name what is unverified on PARTIAL. The bullet is conditional, not a per-task schedule (the issue's over-planning trap). The live prompt is `prompt::assemble`; the flat `JACK_SYSTEM_PROMPT` is only the `AgentConfig::default` fallback, so the previous contract test pinned bytes a live turn never sends. | Implemented in `crates/jack-core/src/prompt.rs` (`SPEC_OPERATING_DISCIPLINE`); graded by `prompt::tests::the_operating_discipline_routes_plan_once_and_verification_at_done` (required phrases present, over-correction phrases absent) and `agents::tests::the_lead_prompt_carries_the_verification_contract` (now asserts the assembled prompt). The issue's measurement — 0 Plan / 0 verification of 193 Agent calls — is the observation. | `docs/AGENTIC_HARNESS_SPEC.md` §2 (delegation), §11.3 | — (unit fixture; no reference behavior reproduced) |

**Non-coverage:** does not prove the model now dispatches Plan or verification on live work; that
needs a lane measurement after a real multi-file task, which this change cannot run here.
