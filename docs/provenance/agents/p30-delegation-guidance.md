# Provenance — agents — P-30 the `Agent` tool's delegation guidance

**Provenance class: `operator-specified` — NOT `observed`.** The reproduced text is
`docs/HARNESS_AGENT_PROMPTS.md` §10, the **operator's own document** (#230 supervisor ruling,
2026-10-18) — the two fenced blocks the document carries are used **verbatim, byte-for-byte**: "put
in verbatim every part the doc reproduces". (This supersedes the earlier "Jack's own text from the §10
checklist" wording.) The one part the document says is **not reproduced in full** (§10, final
paragraph — how to *write* the sub-agent's task, with worked examples) keeps Jack's **existing** text,
marked in the constant's doc comment as the gap; it is not invented. The `input_schema` still mirrors
the observed reference schema (unchanged).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **The `Agent` tool's description (P-30) reproduces both §10 fences verbatim.** The classic-delegation block (when to reach for the Agent tool; do not over-use it; do not re-do the delegated work yourself) and the fork-mode block (an `Agent` call with no `subagent_type` creates a background fork that keeps its output out of context; "**If you ARE the fork** — execute directly"). These fences carry no scrub stand-in, so the assembly-time voice rename leaves them untouched. The document's "not reproduced in full" gap (guidance on writing the task, worked examples) is filled with Jack's existing first/last paragraphs, marked as the gap in the const's doc comment. | Implemented as `SPEC_AGENT_DELEGATION`, `SPEC_AGENT_FORK` and `AGENT_TOOL_DESCRIPTION` in `crates/jack-core/src/agents.rs`; graded by `agents::tests::the_delegation_fences_are_the_spec_text` (each constant == its document fence, byte-for-byte) and `agents::tests::agent_tool_description_carries_the_spec_delegation_fences`. | `docs/HARNESS_AGENT_PROMPTS.md` §10 | `docs/HARNESS_AGENT_PROMPTS.md` §10 (the two fences; the document is its own fixture) |

**Non-coverage:** fork **mode itself** is still not implemented — an omitted `subagent_type` resolves
to the `general-purpose` type, not a background fork that keeps output out of the lead's context. The
description now announces the regime (the document reproduces it), so the register row records the
runtime gap explicitly (`docs/prompt-assembly-plan.md` P-30). The `vendor-voice` / `anthropic-trace`
gates run over this text — the document names no vendor.
