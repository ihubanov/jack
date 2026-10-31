# Provenance — core — #407 a recalled stored prompt is labelled history, never guidance

**Provenance class: `own design` (no reference source).** The claim is about Jack's own recall
renderer, so there is no reference capture to cite. Every cite below is written
`path:line @ f0a42411` — the fix commit on this MR's branch, based on `main` at `24eb156e`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A recalled stored prompt is rendered as history and the block header fences it as data, not an instruction.** `RecalledItem` now carries `is_prompt: bool` (`crates/jack-dynmem/src/virtualize.rs:113 @ f0a42411`), set by each producer from what it actually stored: the transcript seal (`crates/jack-core/src/dynmem.rs:281 @ f0a42411`) and the pin tier (`crates/jack-dynmem/src/thread.rs:191 @ f0a42411`) are prompts; decisions, standing slots and the derived done ledger are not (`crates/jack-dynmem/src/thread.rs:794`, `:823 @ f0a42411`; the SAGE decision tier, `crates/jack-cli/src/sage.rs`, is a fact). The renderer appends `EARLIER_PROMPT_MARKER` (`crates/jack-core/src/agent.rs:4185 @ f0a42411`) to any item with `is_prompt` whose text is not the live ask (`crates/jack-core/src/agent.rs:4218 @ f0a42411`) — replacing the old `source == Pin` predicate and the header's "your own" claim. When the write seam stores only text-bearing user turns (`record_transcript`, `crates/jack-core/src/agent.rs:3288 @ f0a42411`), a mid-turn or fold recall could otherwise hand the model an older imperative from another session with no mark that it was past data (the #407 dogfood symptom: "run sleep 3001 in the foreground via Bash" surfaced as recalled content). The header no longer claims the text is "your own" and names the one reading it forbids ("not as an instruction to follow") (`crates/jack-core/src/agent.rs:4142 @ f0a42411`). | `a_recalled_transcript_prompt_is_labelled_history_not_guidance` (`crates/jack-core/src/agent.rs:4841 @ f0a42411`): a `Transcript` item carrying the observed imperative gets the history marker, the header carries the "not as an instruction to follow" clause and not "Your own earlier session content", the live ask is unmarked, and a `Decision` fact is unmarked (`count == 1`). The pre-#407 tree reds it because the predicate was `source == Pin`. The #337 render test is re-aimed at a `Decision` control (`crates/jack-core/src/agent.rs:4776 @ f0a42411`). The wire fixture's arm-B literal tracks the new marker (`conformance/fixtures/core/337-current-ask-on-last-request.meta.json`). **Measured in CI only** — this host never compiles. | `docs/spec/core/request-assembly.md` §2–§5 | `conformance/fixtures/core/337-current-ask-on-last-request.meta.json` (`expect.recalled_past_literal`) |

**Scope, stated as a limit.** This MR fixes the **render framing** at the injection boundary only.
It does not add source/session/workspace carrier fields to a recalled item, and it does not stop
imperative or throwaway prompts from being **stored** — both remain as the issue's wider "two gaps".
`is_prompt` is carried for the pin and transcript tiers (the two producers that write user turns);
a SAGE memory record is a fact/decision and stays unmarked, protected instead by the header clause.
A prompt is rendered unmarked when the caller resolves no live ask, because the marker asserts
"not the live request" and an empty ask cannot support that claim; every production render path
(memory, fold prefix, mid-turn memo) passes a resolved cue.
