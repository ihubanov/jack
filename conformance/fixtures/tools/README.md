# conformance/fixtures/tools

Evidence for issue **#4** (`docs/spec/tools/tool-set.md`). Captured by pointing the reference
entrypoint at a **local capture gateway** at `ANTHROPIC_BASE_URL` and running one `-p` turn; the
`POST /v1/messages` body carries the tool-definition array. No reference source read.

| File | What it is |
|---|---|
| `tools.json` | The exact `tools` array (name, description, `input_schema`) — authoritative for the pinned commit |
| `request-shape.json` | Request metadata: endpoint path, top-level keys, model, stream, max_tokens, system block count, tool names |

Issue **#35** (`docs/spec/tools/bash-tool.md`) adds the **Bash tool execution behavior** captured
by running real-gateway turns and reading the transcript:

| File | What it is |
|---|---|
| `bash-tool.json` | Bash input schema + observed behavior: cwd/shell, success `toolUseResult` object, stderr-merged-into-stdout, non-zero-exit error form, and the (partially characterized) directory-containment block |

M2 built-in **behavior** captures (spec-first, for #46 and the tools issues):

| File | Spec page | What it is |
|---|---|---|
| `read-glob.json` | `docs/spec/tools/read-glob.md` | Read success (numbered vs raw), offset/limit, missing/empty; Glob match/no-match + nondeterministic `durationMs` |
| `edit-write.json` | `docs/spec/tools/edit-write.md` | the read-before-write gate; Edit absent/non-unique/success; Write create/update strings + `structuredPatch` |
| `grep-tool.json` | `docs/spec/tools/grep.md` | the three `output_mode` shapes; `.gitignore`/hidden semantics + the glob/ignore interaction |

## Capture instrument

`../../tools/capture_gateway.py` — a minimal Anthropic-Messages gateway that logs each request
body and returns a minimal SSE turn. Re-capture:

```
python3 conformance/tools/capture_gateway.py /tmp/capture &
ANTHROPIC_BASE_URL=http://127.0.0.1:8788 node <reference>/dist/cli.mjs -p hi
# then the body of /tmp/capture/req-*.json -> tools.json
```

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`.
The tool set reflects the capturing environment's default configuration (plugins/MCP influence it).

## `invoke-*.meta.json` — the `--invoke-tool` cases (#46, made honest in #135)

Each `invoke-*.meta.json` replays one built-in via `jack --invoke-tool <name> --input <json>` and
compares Jack's `content` (the model-facing string) and `data` (the `toolUseResult`) against what
the **reference** produced for the same input.

**These assert `exact` equality, not `contains` (#135).** A `contains` assertion passes on
different field order, extra or missing fields, or different whitespace — it cannot answer "is
Jack's output exactly as claude-local". Where a difference is legitimate, the fixture lists the
**named normalisers** to apply to BOTH sides (`normalise: [...]`), and nothing else is stripped:
`cwd` (the absolute working directory), `json_canonical` (sorted keys/compact separators, so field
order can't fail a compare), `duration` (`durationMs` is a wall-clock measurement), `pid`,
`session_id`, `timestamp`. A normaliser that strips too much is `contains` under another name — so
each is narrow and each fixture names the ones it needs.

`contains` is kept — with a `why` — only where the output is genuinely non-deterministic in a way
normalisation cannot reach:

| case | why `contains` |
|---|---|
| `invoke-read-success` | the reference appends a trailing, environment-specific `<system-reminder>` (its body carries the local `CLAUDE.md`) to a successful Read; Jack emits none (`crates/jack-tools/src/read.rs:13`). The stable part is the numbered read; the divergence is tracked under **#134**. |
| `invoke-grep-{content,count,files}` | the input has no `path`, so Grep scans the **CWD**, which includes these fixture files (they literally contain the search token). The match set is not stable; the reference capture used an isolated cwd. The stable `file:line:text` shape is asserted. |
| `invoke-todowrite` | the reference's TodoWrite render was never captured as a full output; only the observed substring is on record. |

The exact-equality fixtures fail on a one-character change to Jack's rendering (proven in #135's
MR) and pass on the real binary — so they are a gate, not a claim.
