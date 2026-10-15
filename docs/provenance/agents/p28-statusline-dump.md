# Provenance — agents — P-28 (+ the `--dump-agents` surface, register move)

**Provenance class: `operator-specified` — NOT `observed`.** The structure follows
`docs/HARNESS_AGENT_PROMPTS.md` §7 as a behavioural checklist; the text is **Jack's own**. The JSON
it documents is the **reconciled** field list (`docs/spec/tui/statusline.md` §1), shared with T-34 —
**not** a second schema, and not §7.2's illustrative sketch.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-15 | **The `statusline-setup` sub-agent has its own prompt (P-28).** Read + Edit only (its `tool_allowlist` is `Only([Read, Edit])`); it converts a shell PS1 to a `statusLine` command and documents the JSON the command receives on stdin — **the reconciled field list in `docs/spec/tui/statusline.md` §1**, the same object `T-34` emits (`session_id`, `session_name`, `transcript_path`, `cwd`, `model{id,display_name}`, `workspace{current_dir,project_dir,added_dirs}`, `version`, `output_style{name}`, `context_window{…}` incl. `remaining_percentage`, `rate_limits`, `vim{mode}`, `agent{name,type}`, `worktree`). The fields the reconciliation **dropped** (`cost`/`totalUsd`, the permission `mode`) are absent — asserted. | Implemented to `docs/HARNESS_AGENT_PROMPTS.md` §7 + the reconciliation in `docs/spec/tui/statusline.md` §1; graded by `agents::tests::statusline_setup_documents_the_reconciled_field_list` (the field list, the dropped fields, Read+Edit only). | `docs/spec/tui/statusline.md` §1, `docs/HARNESS_AGENT_PROMPTS.md` §7 | — (unit fixture) |
| 2026-10-15 | **A hidden `jack --dump-agents [--json]` surface.** It prints each sub-agent type's when-to-use text and its **own** system prompt (`own_prompt: true`), or the fallback where a type supplies none. Same contract as its siblings (`--dump-tools`, `--dump-system-prompt`): hidden, present in the default build, exit 0 on success. It is the surface the acceptance runs against the binary — the evidence that a sub-agent is sent its own prompt, not the lead's — rather than a test asserting a string merely exists. | Implemented in `crates/jack-cli/src/dump.rs` over `jack_core::SUBAGENT_TYPES` + `subagent_definition`; graded by `agents::tests::subagent_types_enumerates_every_definition`. | — (Jack's own surface, siblings of `--invoke-tool` #46) | — |

**Register moved in this MR:** the P-20..P-30 rows in `docs/prompt-assembly-plan.md` §3 move from
`ABSENT`/`PARTIAL` to `PRESENT`, each citing the MR that shipped it (!338, !342, !344, !345, this
one); the two **non-coverage** limits are recorded in their own rows (P-24's memory-omission is a
context rule, not prompt text; P-30's fork regime is not implemented). P-31 stays `N/A`.

**Non-coverage:** the TUI side of the statusline (T-34) is jack-tui's; this row documents the
schema it must agree with, both ways, per the register.
