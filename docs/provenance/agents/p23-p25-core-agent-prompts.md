# Provenance — agents — P-23 / P-24 / P-25 the core sub-agent prompts

**Provenance class: `operator-specified` — NOT `observed`.** No row cites an execution of the
reference. The structure follows `docs/HARNESS_AGENT_PROMPTS.md` §3 (general-purpose), §4 (Explore)
and §5 (Plan) as a behavioural checklist; the text is **Jack's own**, never the reference's
reproduced prompt strings. Per `docs/prompt-assembly-plan.md` §1, implementing the structure copies
nothing.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-15 | **`general-purpose` has its own prompt (P-23).** All tools; complete the task fully without gold-plating; end with a concise report for the caller to relay; its named strengths are broad search, multi-file analysis, and multi-step research; prefer editing an existing file to creating one, and do not create docs/READMEs unprompted. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §3; graded by `agents::tests::core_agent_prompts_carry_their_spec_checklist`. `subagent_definition(None)` (and any unknown type) returns it. | `docs/HARNESS_AGENT_PROMPTS.md` §3 | — (unit fixture) |
| 2026-10-15 | **`Explore` has its own prompt (P-24).** Read-only (enforced by the allowlist); a **systematic** investigation — get the lay of the land, search broadly, read the key files, follow the references; **many tool calls** (ten to thirty, not one to three); **always cite file paths and line numbers**; parallel calls where possible. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §4; graded by the same test. | `docs/HARNESS_AGENT_PROMPTS.md` §4 | — (unit fixture) |
| 2026-10-15 | **`Plan` has its own prompt (P-25).** Read-only, no temp files or state-changing commands; explore then design (understand → explore thoroughly → design with trade-offs → detail the steps, dependencies, and pitfalls); **ends with the Critical Files for Implementation list**. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §5; graded by the same test. | `docs/HARNESS_AGENT_PROMPTS.md` §5 | — (unit fixture) |

**Non-coverage:** does not implement the *memory-omission* behaviour the spec also attributes to
Explore (§4: "project memory files are intentionally omitted from its context") — that is a context
rule, not prompt text, and Jack has no memory-file injection to omit yet. `statusline-setup` (P-28,
which must cross-check the `T-34` schema both ways) and the `Agent`-tool delegation guidance (P-30)
are not written here. `vendor-voice` / `anthropic-trace` run over all of it — no section names a
vendor in the binary's voice.
