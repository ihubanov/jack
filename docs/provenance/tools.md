# Provenance — tools

Observation-backed provenance for the **tools** area (spec: `docs/spec/tools/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Tools are declared to the model as a top-level `tools` array (`name`/`description`/`input_schema`) in the `POST /v1/messages` body | captured request body via local gateway at `ANTHROPIC_BASE_URL` | `docs/spec/tools/tool-set.md` §1 | `tools/request-shape.json` |
| 2026-10-04 | Default built-in tool set = 29 tools, with names, descriptions and input schemas | parsed from the captured `tools` array | §2 | `tools/tools.json` |
| 2026-10-04 | Union/nested param shapes (e.g. `SendMessage.message` string-or-object; `AskUserQuestion.questions`) | same capture (`input_schema` inspection) | §2.1 | `tools/tools.json` |
