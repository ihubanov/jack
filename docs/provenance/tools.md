# Provenance — tools

Observation-backed provenance for the **tools** area (spec: `docs/spec/tools/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Tools are declared to the model as a top-level `tools` array (`name`/`description`/`input_schema`) in the `POST /v1/messages` body | captured request body via local gateway at `ANTHROPIC_BASE_URL` | `docs/spec/tools/tool-set.md` §1 | `tools/request-shape.json` |
| 2026-10-04 | Default built-in tool set = 29 tools, with names, descriptions and input schemas | parsed from the captured `tools` array | §2 | `tools/tools.json` |
| 2026-10-04 | Union/nested param shapes (e.g. `SendMessage.message` string-or-object; `AskUserQuestion.questions`) | same capture (`input_schema` inspection) | §2.1 | `tools/tools.json` |
| 2026-10-04 | Bash tool runs in the **session cwd** and via the **user's profile shell** (bash or zsh; `/bin/zsh` observed) | real-gateway runs; `pwd` / `echo $0` | `docs/spec/tools/bash-tool.md` §2 | `tools/bash-tool.json` |
| 2026-10-04 | Bash **success**: `tool_result{is_error:false, content:<output>}` + record `toolUseResult` OBJECT `{stdout,stderr,interrupted,isImage,noOutputExpected}`; **stderr is merged into stdout** (`stderr:""`) | real-gateway run, read transcript | §3, §3.1 | `tools/bash-tool.json` |
| 2026-10-04 | Bash **non-zero exit** = error: `tool_result{is_error:true, content:"Exit code <N>"}` + record `toolUseResult` STRING `"Error: Exit code <N>"` | real-gateway run (`exit 3`) | §4 | `tools/bash-tool.json` |
| 2026-10-04 | Bash working-directory containment: one blocked case observed (#5), but `ls /usr`/sibling listing/`cat /etc/hostname` were ALLOWED → the exact trigger is **not characterized** | #5 probe + #35 sibling/system probes | §5 | `perm/deny-outcomes.json`, `tools/bash-tool.json` |
| 2026-10-04 | `Bash` tool (issue #30): implements `docs/spec/tools/bash-tool.md` §2–§4 — `$SHELL -c <command>` (profile shell, default `/bin/bash`) in the session cwd; success → structured `{stdout,stderr,interrupted,isImage,noOutputExpected}` with **stderr merged into stdout**; non-zero exit → error content `"Exit code <N>"` | Implements the observed Bash execution spec; model-facing shape from the captured `tools` array | `docs/spec/tools/bash-tool.md` §2–§4, `docs/spec/tools/tool-set.md` §2 | `tools/bash-tool.json`, `tools/tools.json` |
