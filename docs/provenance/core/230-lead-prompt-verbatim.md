# Provenance — core — #230 lead-prompt sections from the operator's document

**Provenance class: `operator-specified` — NOT `observed`.** No row cites an execution of the
reference. The prompt text is `docs/HARNESS_AGENT_PROMPTS.md`, the **operator's own document**
(#230 operator ruling, 2026-10-17): the application's prompt sections are used **verbatim** — only
the document's own `{{PLACEHOLDERS}}` substitute — which supersedes the earlier "Jack's own text"
approach (`docs/prompt-assembly-plan.md` §1). The document is written by the operator, not captured
from the reference, so it reproduces no reference behavior and owes no capture fixture.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-17 | **The lead-prompt sections are the operator's document, byte-for-byte.** §2.1 identity, §2.2 intro, §2.3 System, §2.4 Doing tasks, §2.5 Executing actions with care, §2.6 Using your tools, §2.7 Tone and style, §2.8 Output efficiency are each the fenced text of `docs/HARNESS_AGENT_PROMPTS.md` §2 verbatim — not a paraphrase. `docs/prompt-assembly-plan.md` §1 named this as an open operator decision; the 2026-10-17 note on #230 rules it: the document is the prompt text. | Implemented as the `SPEC_*` constants in `crates/jack-core/src/prompt.rs`; graded by `prompt::tests::every_static_section_matches_its_spec_fence` (constant == fence) and `prompt::tests::assembled_prompt_contains_every_spec_fence` (assembled carries each fence). | `docs/HARNESS_AGENT_PROMPTS.md` §2.1–§2.8 | `docs/HARNESS_AGENT_PROMPTS.md` §2 (the fences; the document is its own fixture) |
| 2026-10-18 | **The scrub stand-ins are renamed to the product's own name at assembly.** §1 "Scrubbing" of the document calls the product **"the CLI"** and its persona **"the Assistant"** — stand-ins for the real names, not prompt content. Supervisor ruling (2026-10-18): render them as the product's own name in the binary (identity reads "You are Jack, …"), **everything else byte-for-byte**. Implemented as the single named `VOICE_SUBSTITUTIONS` table applied by `assemble_with`, so the `SPEC_*` constants keep the document's bytes while the **assembled** output carries the product name. The bare token `CLI` where the document uses it generically (e.g. "CLI/script changes", §6) is **not** an entry and stays as written. | `crates/jack-core/src/prompt.rs` `VOICE_SUBSTITUTIONS` + `apply_voice`; graded by `prompt::tests::the_voice_stand_ins_are_renamed_at_assembly` (identity names the product; no stand-in survives), `prompt::tests::golden_assembled_prompt_bytes` and `assembled_prompt_contains_every_spec_fence` (fence + substitution). | `docs/HARNESS_AGENT_PROMPTS.md` §1 "Scrubbing", §2.1 | `docs/HARNESS_AGENT_PROMPTS.md` §2.1 |

**Non-coverage:** §2.9 `# Session-specific guidance` and §2.11 `# Environment` (fence + placeholder
substitution), and the sub-agent prompts §3–§10, are not yet rebuilt to the document (slice 2); the
sections above are the ones currently landed. The `vendor-voice` and `anthropic-trace` gates run over
this text — the document names no vendor, and the product's own name is not a vendor name.
