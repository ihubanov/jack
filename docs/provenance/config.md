# Provenance — config

Observation-backed provenance for the **config** area (spec: `docs/spec/config/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-04 | Config home = `CLAUDE_CONFIG_DIR` if set, else `$HOME/.claude-local` | `--debug` runs E1/E2; created-tree diff | `docs/spec/config/config-resolution.md` §1 | `config/config-home-layout.txt` |
| 2026-10-04 | Settings layers: managed `/etc/claude-code/managed-settings.json`, user `<home>/settings.json`, project `<cwd>/.claude-local/settings.json`, local `<cwd>/.claude-local/settings.local.json` | `--debug` path log (E1/E4) | §2 | `config/settings-layers.txt` |
| 2026-10-04 | Managed content dir = `/etc/claude-code/.claude-local/` (e.g. `skills`) | `--debug` "Loading skills from" (E1/E4) | §2 | `config/settings-layers.txt` |
| 2026-10-04 | Project settings resolve from **cwd only** — no ancestor/git-root walk | E5b, E5c `--debug` path log | §3 | `config/project-root-no-walk.txt` |
| 2026-10-04 | Legacy `.claude/settings.json` (project) is **not** read; only `.claude-local/` | E5a `--debug` path log | §4 | `config/legacy-claude-not-read.txt` |
| 2026-10-04 | Config-home layout: `.claude.json` (atomic tmp+rename), `projects/<slug>` (`/`→`-`), sessions/, plugins/, backups/, debug/ | filesystem diff after E1 | §5 | `config/config-home-layout.txt` |
| 2026-10-04 | XDG: `~/.cache/claude-cli-nodejs/<slug>/`, `~/.local/share/claude-local/` | filesystem diff after E2 | §6 | `config/config-home-layout.txt` |
| 2026-10-04 | Launcher `run.sh --profile NAME` loads `<reftree>/.env.NAME` (missing → `Error: … not found`, exit 1) | executed `probe-reference.sh --profile testprof --version` | §7 | `config/env-profile-probe.txt` |
| 2026-10-04 | Env surface in effect: `ANTHROPIC_*` (wire/auth), `CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_*` | env dump in the reference's shell (values redacted) | §8 | `config/env-vars-present.txt` |
| 2026-10-04 | Entrypoint binds UDS inbox at `/tmp/claude-local-<uid>/<pid>.sock` | `--debug` `[uds] inbox bound` (E1) | §9 | `config/settings-layers.txt` |
| 2026-10-04 | Settings **layer precedence** (feeds #57): resolved `model` (env `ANTHROPIC_MODEL*` unset) — `--settings` > **local** > **project** > **user**; an env var (`ANTHROPIC_MODEL`) overrides every settings layer | real entrypoint + capture gateway, request body `model` per layer combo | `docs/spec/config/config-resolution.md` §2.1 | `config/layer-precedence.json` |
| 2026-10-04 | Hidden surface `jack --dump-config <key>` (#56): resolves a top-level settings key through the established precedence (`--settings` > local > project > user) and prints the winner as a bare string; unknown key → exit 2. Sibling of `--invoke-tool` | Surface exercised against a scratch tree (distinct `model` per layer) via `conformance/run.sh` — now active | `docs/spec/config/config-resolution.md` §2.1 | `config/invoke-layer-precedence.meta.json` |

