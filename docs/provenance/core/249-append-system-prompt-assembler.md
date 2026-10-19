# Provenance — core — #249 `--append-system-prompt` goes through the assembler

**Not reference behavior — an execution of the SHIPPED Jack binary.** No row cites a reference
source read. The behavior is the composed system prompt at the `jack --dump-system-prompt` wire
seam, which is the same `session_facts::compose` the live `-p` turn and the TUI send, so the dumped
bytes are the sent bytes by construction.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-19 | **`--append-system-prompt` no longer bypasses the prompt assembler (#249).** Before the fix `main.rs::system_override` folded the append into a flat `JACK_SYSTEM_PROMPT + append` string, so `session_facts::compose` took its `Some` branch and never called `jack_core::prompt::assemble` — the appended session dropped **every** conditional section (`# Environment` P-13, `# Language` P-14, `# Output Style` P-15, `# MCP Server Instructions` P-16, the scratchpad P-17, function-result clearing P-18, memory files P-12). The append now rides as its own argument (`system_append`) and is applied **after** assembly, on top of the assembled prompt; `--system-prompt` keeps its REPLACE semantics (#155 S1), so the two flags no longer converge. | the shipped binary: `jack --dump-system-prompt --append-system-prompt X` carried no `# Environment` before the fix (found while closing P-13, #230 note 9935) and carries it after; graded at the wire seam by `crates/jack-cli/tests/dump.rs::dump_system_prompt_appends_through_the_assembler` (the append preserves `# Environment` and lands after it) and `dump_system_prompt_replace_replaces_rather_than_appends` (the replace still drops it). No reference source read. | `docs/spec/core/cli-surface.md` §3 (flags table); `docs/spec/core/system-prompt.md` | `crates/jack-cli/tests/dump.rs` (the `--dump-system-prompt` wire tests; they run no reference claim) |
