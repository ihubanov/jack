# Provenance — agents — P-21 / P-22 sub-agent definitions and the environment trailer

**Provenance class: `operator-specified` — NOT `observed`.** No row here cites an execution of the
reference. The prompt text is `docs/HARNESS_AGENT_PROMPTS.md` — the **operator's own document**
(#230 operator ruling, 2026-10-17): §9 (fallback + trailer) is used **verbatim**, byte-for-byte, with
the assembly-time voice rename applied. (This supersedes the earlier "Jack's own text" wording.) The
document is written by the operator, not captured from the reference.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-15 | **A sub-agent runs on its OWN system prompt, not the lead's (P-21).** The definition record carries the type name, the when-to-use text shown to the lead, the model choice (`inherit` or a named model), and the sub-agent's own system prompt; the tool allow/deny list stays in the existing `tool_allowlist` (one source of truth, reachable via `SubagentDefinition::allowlist`). `crates/jack-cli/src/subagents.rs`'s `ChildFactory::build` no longer inherits the lead's `system` — it sets Jack's own sub-agent prompt. Before this the child was built from the lead's config, so every sub-agent discipline (Explore's read-only habit, Plan's refusal to write, the verifier's `VERDICT:` contract) was unenforced by construction. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §1; graded by `agents::tests::definition_record_carries_type_when_to_use_model_and_system` and `agents::tests::subagent_runs_on_its_own_prompt_not_the_leads` (the prompt must not contain the lead's `JACK_SYSTEM_PROMPT`). | `docs/HARNESS_AGENT_PROMPTS.md` §1 | — (unit fixtures in the test module) |
| 2026-10-17 | **The environment trailer (P-22) is the document's §9 Notes fence verbatim.** After its own prompt, a sub-agent receives the §9 `Notes:` text byte-for-byte (cwd **resets between bash calls**, absolute paths in the report, no emoji, no colon before a tool call), then the **lead's `# Environment` block**. The §9 fence's own `{{ENVIRONMENT BLOCK}}` placeholder line is substituted by that block — **reused, never re-rendered here** (the assembler's render, P-01/P-02/P-13). | Implemented as `SUBAGENT_TRAILER_NOTES` in `crates/jack-core/src/agents.rs`; graded by `agents::tests::the_trailer_is_the_spec_notes_fence` (constant == the fence minus the placeholder), `trailer_states_the_cwd_reset_as_a_correctness_note`, and `trailer_reuses_the_assembler_environment_block`. | `docs/HARNESS_AGENT_PROMPTS.md` §9, §2.11 | `docs/HARNESS_AGENT_PROMPTS.md` §9 |
| 2026-10-17 | **The fallback prompt (P-29) is the document's §9 fence verbatim.** A definition that supplies no prompt of its own still gets the §9 fallback, byte-for-byte. | Implemented as `FALLBACK_SUBAGENT_PROMPT`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` and `agents::tests::subagent_runs_on_its_own_prompt_not_the_leads`. | `docs/HARNESS_AGENT_PROMPTS.md` §9 | `docs/HARNESS_AGENT_PROMPTS.md` §9 |

**Non-coverage:** does not write the individual sub-agent prompts (P-23..P-29); does not render the
`# Environment` block (that is the assembler's, P-01/P-02/P-13). The `vendor-voice` and
`anthropic-trace` gates run over all of this text — no prompt section names a vendor in the binary's
voice.
