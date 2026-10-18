# Provenance — agents — P-28 (+ the `--dump-agents` surface, register move)

**Provenance class: `operator-specified` — NOT `observed`.** The prompt text is
`docs/HARNESS_AGENT_PROMPTS.md` §7, the **operator's own document** (#230 operator ruling,
2026-10-17) — used **verbatim**, byte-for-byte, with the assembly-time voice rename applied. (This
supersedes the earlier "Jack's own text from the §7 checklist" wording.) The JSON it documents is the
reconciled field list (`docs/spec/tui/statusline.md` §1), shared with T-34 — and the §7 fence already
carries that list, so they agree by construction.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-17 | **The `statusline-setup` sub-agent's prompt (P-28) is the document's §7 fence verbatim.** Read + Edit only (its `tool_allowlist` is `Only([Read, Edit])`); the §7 text converts a shell PS1 to a `statusLine` command and documents the JSON the command receives on stdin. The fields the reconciliation dropped (`cost`/`totalUsd`, the permission `mode`) are absent from the fence — asserted. | Implemented as `STATUSLINE_SETUP_SUBAGENT_PROMPT` in `crates/jack-core/src/agents.rs`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` (constant == fence) and `agents::tests::statusline_setup_documents_the_reconciled_field_list`. | `docs/HARNESS_AGENT_PROMPTS.md` §7, `docs/spec/tui/statusline.md` §1 | `docs/HARNESS_AGENT_PROMPTS.md` §7 |
| 2026-10-15 | **A hidden `jack --dump-agents [--json]` surface.** It prints each sub-agent type's when-to-use text and its **own** system prompt (`own_prompt: true`), or the fallback where a type supplies none. It emits the **rendered** prompt (`jack_core::subagent_own_prompt`, the voice rename applied), not the raw document fence, so no scrub stand-in reaches this shipped surface (#230 supervisor ruling). Same contract as its siblings: hidden, present in the default build, exit 0 on success. | Implemented in `crates/jack-cli/src/dump.rs` over `jack_core::SUBAGENT_TYPES` + `subagent_own_prompt`; graded by `agents::tests::subagent_types_enumerates_every_definition`. | — (Jack's own surface, siblings of `--invoke-tool` #46) | — |

**Register moved in this MR:** the P-20..P-30 rows in `docs/prompt-assembly-plan.md` §3 move from
`ABSENT`/`PARTIAL` to `PRESENT`, each citing the MR that shipped it (!338, !342, !344, !345, this
one); the two **non-coverage** limits are recorded in their own rows (P-24's memory-omission is a
context rule, not prompt text; P-30's fork regime is not implemented). P-31 stays `N/A`.

**Non-coverage:** the TUI side of the statusline (T-34) is jack-tui's; this row documents the
schema it must agree with, both ways, per the register.
