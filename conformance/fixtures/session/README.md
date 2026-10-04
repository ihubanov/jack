# conformance/fixtures/session

Evidence for issue **#3** (`docs/spec/session/session-store.md`). All of it is **observed** by
running the reference entrypoint with a controlled `CLAUDE_CONFIG_DIR`, `HOME` and cwd, then
listing and reading what it wrote — no reference source was read.

| File | What it is |
|---|---|
| `transcript.jsonl` | A raw observed session transcript (`projects/<slug>/<id>.jsonl`), 1 turn that used the `Bash` tool — the authoritative line/record shape for the pinned commit |
| `session-layout.json` | Paths, the project-slug rule, record types + field sets, message-block shapes, and the `toolUseResult` record-level shape |
| `resume-errors.json` | Resume/fork/continue/no-persistence semantics + the byte-exact stderr & exit codes for resume failures |
| `live-registry.json` | A `sessions/<pid>.json` live-registry entry (socket path / name / agentId redacted) + the legacy `<uuid>` marker format |

## Controlled runs (for reproduction)

All runs: `node <reference>/dist/cli.mjs …` with `CLAUDE_CONFIG_DIR=/tmp/jsess/cfg
HOME=/tmp/jsess/home` and cwd `/tmp/jsess/cwd`.

- **S1** `-p "Reply with exactly the word: ok" --session-id <uuid> --output-format json` — creates
  the transcript; re-run with `--resume <uuid>` grows the same file.
- **S2 (tool)** cwd `/tmp/jsess2/cwd`:
  `-p "Use the Bash tool to run exactly: echo hello-jack…" --session-id <uuid>
  --permission-mode bypassPermissions --output-format json` — produced `transcript.jsonl`.
- **S3** `--resume <uuid> --fork-session` — new file, copies parent records.
- **S4** `--no-session-persistence` — no file written.
- **S5** `-c` — continues the most recent session in cwd.
- **S6** resume failures (see `resume-errors.json`).

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
