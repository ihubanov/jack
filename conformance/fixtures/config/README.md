# conformance/fixtures/config

Evidence captured for issue **#2** (`docs/spec/config/config-resolution.md`). All of it is
**observed** by running the reference entrypoint with a controlled environment — no reference
source was read.

The primary instrument is the CLI's own `--debug` log, which prints the exact filesystem paths it
consults. Timestamps are stripped from the recorded lines (they are non-deterministic); the
message text and paths are verbatim.

| File | What it shows |
|---|---|
| `settings-layers.txt` | The four settings-layer paths (managed / user / project / local) and the skills-dir line, for two controlled runs |
| `project-root-no-walk.txt` | Project settings resolve from **cwd only** — not an ancestor, not the git root |
| `legacy-claude-not-read.txt` | A legacy `.claude/settings.json` in cwd is **ignored** (only `.claude-local/` is read) |
| `config-home-layout.txt` | The tree created under a fresh `CLAUDE_CONFIG_DIR`, and the `$HOME` paths used when it is unset |
| `env-profile-probe.txt` | `run.sh --profile NAME` → loads `<reftree>/.env.NAME` (error string on a missing profile) |
| `env-vars-present.txt` | Names of the `ANTHROPIC_*`/`CLAUDE_*` env vars in effect (values redacted) |

## Controlled runs (for reproduction)

- **E1** `CLAUDE_CONFIG_DIR=/tmp/probe/cfgA node dist/cli.mjs --debug -p "say hi"` (cwd = repo worktree)
- **E2** `env -u CLAUDE_CONFIG_DIR HOME=/tmp/probe/homeB node dist/cli.mjs -p "say hi"`
- **E4** `env -u CLAUDE_CONFIG_DIR HOME=/tmp/probe/homeD … --debug -p "say hi"` (both `~/.claude` and `~/.claude-local` present)
- **E5a** cwd `/tmp/probe/projE` with legacy `.claude/settings.json`, no `.claude-local/`
- **E5b** cwd `/tmp/probe/top/sub`; ancestor `/tmp/probe/top/.claude-local/settings.json` exists
- **E5c** cwd `/tmp/probe/gitr/a/b` (git repo); `/tmp/probe/gitr/.claude-local/settings.json` exists

Captured against reference commit `77c04285d2e48c3cc1f7aa08d6bd65918097e9d8` (see `reference.lock`).
