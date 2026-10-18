# Provenance — agents — P-23 / P-24 / P-25 the core sub-agent prompts

**Provenance class: `operator-specified` — NOT `observed`.** No row cites an execution of the
reference. The prompt text is `docs/HARNESS_AGENT_PROMPTS.md` — the **operator's own document**
(#230 operator ruling, 2026-10-17): §3 (general-purpose), §4 (Explore) and §5 (Plan) are used
**verbatim**, byte-for-byte, with only the assembly-time voice rename applied (see the core
`230-lead-prompt-verbatim.md` fragment). This **supersedes** the earlier "Jack's own text, written
from the §N checklist" approach (`docs/prompt-assembly-plan.md` §1); the document is written by the
operator, not captured from the reference.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-17 | **`general-purpose` (P-23) is the document's §3 fence verbatim.** All tools; the §3 text is carried byte-for-byte. `subagent_definition(None)` (and any unknown type) returns it. | Implemented as the `GENERAL_PURPOSE_SUBAGENT_PROMPT` constant in `crates/jack-core/src/agents.rs`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` (constant == fence) and `agents::tests::core_agent_prompts_carry_their_spec_fence`. | `docs/HARNESS_AGENT_PROMPTS.md` §3 | `docs/HARNESS_AGENT_PROMPTS.md` §3 (the fence is its own fixture) |
| 2026-10-17 | **`Explore` (P-24) is the document's §4 fence verbatim.** Read-only is still enforced by the allowlist; the §4 text (systematic investigation, many tool calls, cite paths and line numbers) is carried byte-for-byte. | Same constant mechanism; graded by the same two tests. | `docs/HARNESS_AGENT_PROMPTS.md` §4 | `docs/HARNESS_AGENT_PROMPTS.md` §4 |
| 2026-10-17 | **`Plan` (P-25) is the document's §5 fence verbatim.** Read-only allowlist unchanged; the §5 text (README-only process, the Critical Files for Implementation trailer) is carried byte-for-byte. | Same constant mechanism; graded by the same two tests. | `docs/HARNESS_AGENT_PROMPTS.md` §5 | `docs/HARNESS_AGENT_PROMPTS.md` §5 |

**Non-coverage:** the *memory-omission* behaviour the spec attributes to Explore (§4: "project memory
files are intentionally omitted from its context") is a context rule, not prompt text, and Jack has no
memory-file injection to omit yet. `verification` (§6), `statusline-setup` (§7), the takeover agent
(§8), the fallback + trailer (§9) and the `Agent`-tool delegation guidance (§10) are handled in their
own fragments. `vendor-voice` / `anthropic-trace` run over all of it — the document names no vendor,
and the product's own name is not a vendor name.
