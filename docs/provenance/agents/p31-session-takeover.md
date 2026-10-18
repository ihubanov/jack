# Provenance — agents — P-31 the session-takeover sub-agent prompt

**Provenance class: `operator-specified` — NOT `observed`.** The prompt text is
`docs/HARNESS_AGENT_PROMPTS.md` §8, the **operator's own document** (#230 operator ruling,
2026-10-17). The document marks this agent's prompt *generalised*; the supervisor ruling (2026-10-18)
is that the **generalised text IS the spec** — used **verbatim as written**, not re-verbatim-ified and
not reworded to be more specific. Its `CLI` tokens name command-line **applications** ("an upstream
CLI installation", "this CLI" install), not the product stand-in, so the assembly-time voice rename
does not touch them (the bare-`CLI` ruling).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-18 | **The `claude-takeover` sub-agent's prompt (P-31) is the document's §8 generalised fence verbatim, and the agent is registered.** It migrates project config and chat transcripts from an upstream CLI installation into Jack and sets up session takeover; it uses the prompt's `takeover` subcommand, reads the upstream config READ-ONLY, and reports the resume command. The §8 fence carries no product stand-in, so it is unrenamed. | Implemented as `SESSION_TAKEOVER_SUBAGENT_PROMPT` (and wired into `subagent_definition(Some("claude-takeover"))`) in `crates/jack-core/src/agents.rs`; graded by `agents::tests::every_agent_prompt_matches_its_spec_fence` (constant == fence) and `agents::tests::takeover_prompt_is_the_generalised_spec_text_verbatim`. | `docs/HARNESS_AGENT_PROMPTS.md` §8 | `docs/HARNESS_AGENT_PROMPTS.md` §8 |

**Non-coverage:** the `takeover` **subcommand** the prompt names is not yet implemented in Jack — the
prompt presupposes it (register row P-31, `docs/prompt-assembly-plan.md` §3). The agent is registered
with its own prompt and Read/Edit/Write/Bash/Glob/Grep allowlist; the surface it drives is still the
gap. The `vendor-voice` / `anthropic-trace` gates run over this text — the document names no vendor.
