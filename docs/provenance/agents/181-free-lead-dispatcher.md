# Provenance — agents / free-lead dispatcher wiring (#181)

Provenance for the **second half** of the free-lead crown jewel: not the seam
(`docs/provenance/agents/180-free-lead.md`, `crates/jack-core/src/agents.rs`) but the **wiring of
that seam into the shipped binary** (`crates/jack-cli`). #180 landed the library half — the
`SubagentRunner`, `BackgroundDispatcher` trait and `NotificationChannel` — but nothing in
`jack-cli` attached a dispatcher, advertised the `Agent` tool, or handed the lead a report
channel, so the shipping binary took the seam's error branch ("run_in_background subagents are
not yet supported …") and the model could not call `run_in_background` at all. That is the #140
shape (library has it, CLI refuses it), second instance.

**Jack's own design, not an observation.** The `Agent` tool's model-facing schema (including the
`run_in_background` boolean) is observed (fixture `conformance/fixtures/agents/tools-agents.json`);
the **execution** round-trip (`tool_use` → spawn → `tool_result`) is explicitly out of observation
(spec §2.3/§4), and the dispatcher is the trait `agents.rs` already names as "not part of this
seam". No execution of the reference was performed for any row below — none could be.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-13 | **NOT OBSERVED — Jack's own design:** `jack-cli` now wires the free-lead seam. The `Agent` tool is advertised to the model in the live `-p`/held turn (`crates/jack-cli/src/turn.rs`) and the interactive launch (`crates/jack-cli/src/interactive.rs`); a real `BackgroundDispatcher` (`subagents::RuntimeDispatcher`) runs each `run_in_background` child on this process's tokio runtime and deposits its terminal report on the shared `NotificationChannel`, attributed to its `SpawnHandle`; the lead (`Agent::with_background_reports`) drains that channel at the top of each turn, so the report folds in without a user prompt. Before this, the binary refused `run_in_background` and the model had no `Agent` tool. **No reference execution produced this** — the round-trip is out of observation by construction. | Jack design (plan §5; `agents.rs` non-observation) — verified end-to-end by the M7 `free_lead` capture against the built binary, not a reference run | `docs/spec/agents/orchestration.md` §3 H2, §4.1, §7 | — |
| 2026-10-13 | The `Agent`-tool runner and the lead share **one** `AnthropicWire` (`subagents::SharedProvider`, an `Arc`), because `AnthropicWire` is not `Clone`; a child's tools are the built-in set narrowed by the spec's `ToolAllowlist` and judged by the same permission-gated runtime as the lead's. **Jack's own design, NOT observed.** | Jack design (no reference counterpart observed) | `docs/spec/agents/orchestration.md` §3 H2 | — |
| 2026-10-13 | The M7 crown-jewels gate reads the base URL Jack **actually** reads: `JACK_BASE_URL`, the name #153 made canonical (`jack_config::BASE_URL_KEYS`). The gate previously read `ANTHROPIC_BASE_URL` — a name #153 **deleted** — so it could block on a variable Jack no longer consults and launch the binary with no base URL. The self-test now proves the gate **BLOCKS when `JACK_BASE_URL` is unset** (rc 2, no verdict), so the same rot cannot recur silently on the next rename. | Gate is Jack's own (`conformance/gates/m7-crown-jewels/gate.py`); both the block and the free-lead capture are generated from a Jack run, not the reference | — | — |
