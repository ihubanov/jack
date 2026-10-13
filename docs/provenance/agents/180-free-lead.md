# Provenance — agents / free lead (#180)

Provenance for the free-lead seam (`docs/spec/agents/orchestration.md`, plan §0
`JACK_REWRITE_PLAN.md:49`). **Jack's own design, not an observation.** The `Agent` tool's
*model-facing* schema — including the `run_in_background` boolean — is observed (fixture
`conformance/fixtures/agents/tools-agents.json`). What is **not** observed, and is recorded here
so it is never read as parity: the **execution** round-trip (`tool_use` → spawn → `tool_result`)
is explicitly not reproduced by observation (`crates/jack-core/src/agents.rs:6`, spec §2.3/§4),
and the report-back contract is Jack's own (plan §5 names the agent loop a core concern). No
execution of the reference was performed for any row below — none could be.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-12 | The observed **input** half only: the `Agent` tool advertises a `run_in_background` boolean property | captured `POST /v1/messages` body via the capture gateway (reused from the M0 fixture) | `docs/spec/agents/skills-subagents-teams.md` §2.2 | `agents/tools-agents.json` |
| 2026-10-12 | **NOT OBSERVED — Jack's own design:** a `run_in_background` spec is dispatched off the lead's turn; `SubagentRunner` returns a `SpawnHandle` at once (the lead does not block); the child's terminal report is deposited on a `NotificationChannel` attributed to that handle; the lead folds it in on its next turn (orchestration spec §4.1 required result-return, §7 invariant 9). **No execution of the reference produced this** — the round-trip is out of observation by construction. | Jack design (plan §5; `agents.rs:6` non-observation) — unit tests in-crate, not a reference run | `docs/spec/agents/orchestration.md` §3 H2, §4.1, §7 | — |
| 2026-10-12 | `BackgroundDispatcher` — the "scheduler/notification channel that is not part of this seam" (`agents.rs:330`) — is a **trait whose contract jack-core owns** (dispatch returns before the child finishes; the report must land on the channel). No scheduler is executed or observed in this crate; the caller supplies the runtime. | Jack design (no reference counterpart observed) | `docs/spec/agents/orchestration.md` §3 H2 | — |
| 2026-10-12 | M7 crown-jewels gate gains a `free_lead` capture key with a **negative sample**: a transcript carrying the seam's error string scores FAIL, an empty capture INVALID — so the gate can now go red for the jewel's absence (it could not before). | Gate is Jack's own (`conformance/gates/m7-crown-jewels/gate.py`); the M7 capture is generated from a Jack run, not the reference | — | — |
