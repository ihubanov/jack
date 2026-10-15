# Provenance — agents — P-30 the `Agent` tool's delegation guidance

**Provenance class: `operator-specified` — NOT `observed`.** No row cites an execution of the
reference. The structure follows `docs/HARNESS_AGENT_PROMPTS.md` §10 as a behavioural checklist; the
text is **Jack's own**, never the reference's reproduced prose. The `input_schema` still mirrors the
observed reference schema (unchanged); only the description *text* is Jack's.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-15 | **The `Agent` tool's description carries Jack's delegation guidance (P-30).** When to reach for a sub-agent (the task matches a type's description; independent searches can run in parallel; the raw output would otherwise fill the lead's context); when **not** to (not on every turn, and once delegated, do not repeat the work yourself — it duplicates effort); and how to write the task (the goal, the constraints, and exactly what is wanted back, naming the files/paths/symbols already known — the sub-agent starts with **no history but the prompt**). | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §10; graded by `agents::tests::agent_tool_description_carries_delegation_guidance`. | `docs/HARNESS_AGENT_PROMPTS.md` §10 | — (unit fixture) |

**Non-coverage:** the spec's **fork regime** ("calling the Agent tool without a `subagent_type`
creates a fork …") is **not** implemented and is not described here. Jack has no fork mode: an omitted
`subagent_type` resolves to the `general-purpose` type, not a background fork that keeps output out of
context. A description that announced a fork Jack does not have would be a lie in the prompt
(`docs/prompt-assembly-plan.md` §6: a conditional section lands with the feature it is conditional
on). The `vendor-voice` / `anthropic-trace` gates run over this text.
