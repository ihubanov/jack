# Provenance — tui — #199 tool-result truncation

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | A large **Bash** result is not handed on whole: the reference persists it and gives the model a `<persisted-output>` block that names the size (`Output too large (223.5KB).`), the saved `tool-results/<id>.txt` path, and a `Preview (first 2KB):` slice. | Ran the reference (`dist/cli.mjs` @ 77c0428) `-p` through `conformance/tools/wire_capture_proxy.py` (8890 → local gateway); read the model-facing `tool_result` on the NEXT request's `messages`. A `seq 1 40000` Bash (223.5KB / 40 000 lines) produced the block verbatim. | `docs/spec/tui/tool-result-truncation.md` §1.1 | `conformance/fixtures/tui/199-tool-result-truncation.json` |
| 2026-10-14 | A whole-file **Read** above the cap is **refused**, not truncated — it names the size and the remedy: `File content (620KB) exceeds maximum allowed size (256KB). Use offset and limit parameters …`. A Read within the cap is returned in full (observed: 4 000 lines / 38KB, untruncated). | Same run: a 620KB file `Read` produced the refusal; a 38KB file `Read` returned every line. | `docs/spec/tui/tool-result-truncation.md` §1.2 | `conformance/fixtures/tui/199-tool-result-truncation.json` |

**Not observed (recorded so it is not mistaken for evidence):** the literal `… +N lines` suffix named in
#199's prose. The executions produced the two wordings above. Per the #199 gate, the cap and its
wording are what the execution produced.

**Jack design is NOT a row here.** Jack's intent (cap the rendered tool result; the `strip_read_gutter`
over-application is jack-tui's own bug) is stated in the spec page §2, separated from this
observation axis.
