# Provenance — agents — #420 continuing a named sub-agent

**Provenance class: `observed` for the contract, `ours` for the mechanism.** The contract is the
captured `Agent` description (`conformance/fixtures/tools/tools.json`): "Each Agent invocation
starts fresh — provide a complete task description", and "To continue a previously spawned agent,
use SendMessage with the agent's ID or name as the `to` field. The agent resumes with its full
context preserved." The captured `name` property says the same in shorter form: "Makes it
addressable via SendMessage({to: name}) while running."

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A repeated `name` never resumes: `Agent` always starts a fresh child, and the result says so.** A foreground spawn carrying `name` prefixes its folded report with `New agent "<name>" (spawn <id>) — a fresh agent, not a continuation of an earlier one`. Before this the result was the bare report, so a second dispatch of the same name read as the first worker's completion (the lane's report on #420). | `crates/jack-core/src/agents.rs`, `SubagentRunner::spawn`; graded by `agents::tests::a_name_continues_via_sendmessage_and_a_second_agent_starts_fresh` (the fresh child's first request carries exactly one message — the new prompt). | `docs/spec/agents/skills-subagents-teams.md` §2.2 | `conformance/fixtures/tools/tools.json` (`Agent` description, `name` property) |
| 2026-10-30 | **`SendMessage {to: <name>}` continues the named child with its full context.** A foreground spawn that carried `name` is kept (child + the conversation it ended on) and a message to that name runs that child again with the message appended; the reply becomes the tool result. Before this the name only appended to a file team inbox that no child ever read, so the call reported success for work that could not happen. A name this session never spawned (or one that aged out of the bounded registry) keeps the observed file-inbox route. | `crates/jack-core/src/agents.rs` (`SpawnedAgents`), `crates/jack-core/src/team.rs` (`SendMessageRunner::with_spawned`); graded by the same test — the child's second request is `[prompt, report, message]` and no inbox file is written. | `docs/spec/agents/skills-subagents-teams.md` §2.2, §3.2 | `conformance/fixtures/peer/team-inbox.json` (the inbox route, unchanged for an unowned name) |

**Declared divergence — when a name is addressable.** The capture says addressable "while
running"; Jack continues a **finished foreground** child. A `run_in_background` child runs in this
process with no inbound mailbox, so messaging it mid-run is not implemented and is not claimed: a
summary of the background child's report still arrives on the notification channel (#306/#383).
The registry holds the last eight named spawns; a name that ages out is no longer continuable and
falls back to the inbox. This bound is `CONTINUABLE_AGENTS` in `agents.rs`.

**Surface limit.** The interactive host advertises no `SendMessage` (#216), so a name there has no
continue path at all; the fresh-agent prefix is the whole cure on that surface. Only the `-p` path
wires the registry into a `SendMessage` runner.
