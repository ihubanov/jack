# Spec: Config & environment resolution — config dir, settings layers, `.env`

**Area:** `area::config` · **Issue:** #2 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see *Reference revision* in `docs/spec/core/cli-surface.md` §8)
**Oracle:** the reference CLI entrypoint `dist/cli.mjs`, executed directly with a **controlled
environment** (`CLAUDE_CONFIG_DIR`, `HOME`, cwd). The CLI's own `--debug` log is the primary
instrument — it prints the exact filesystem paths it reads.

> Clean-room reference material. Every claim cites an **observation** of the running binary;
> no reference source was read. Fixtures in `conformance/fixtures/config/`.

---

## 1. The config home ("config dir")

The CLI has a single **config home** directory that holds `.claude.json` (main state/config),
`settings.json`, and the `projects/`, `sessions/`, `plugins/`, `backups/`, `debug/` subdirs.

**Resolution rule (observed):**

1. If `CLAUDE_CONFIG_DIR` is set → that path is the config home.
2. Otherwise → `$HOME/.claude-local`.

**Observation E1:** `CLAUDE_CONFIG_DIR=/tmp/probe/cfgA node dist/cli.mjs --debug -p "say hi"` →
the run created and used `/tmp/probe/cfgA/{.claude.json,projects/,sessions/,plugins/,backups/,debug/}`.
Fixture `fixtures/config/config-home-layout.txt` (the created tree).

**Observation E2:** with `CLAUDE_CONFIG_DIR` unset and `HOME=/tmp/probe/homeB`, the run created
and used `/tmp/probe/homeB/.claude-local/…` (note the dir name **`.claude-local`**, the fork's
default, not `.claude`). Fixture `fixtures/config/config-home-layout.txt`.

**Note:** the fork's default user config dir name is `.claude-local`. Jack's target is `.jack` /
`~/.jack` with legacy read-through (plan §4.4) — that is **Jack's** design, not the reference's
observed behaviour; the reference reads `.claude-local` only (see §4).

---

## 2. Settings layers (exact paths)

Settings are loaded from four layer files. The exact paths, taken verbatim from the `--debug`
log of a controlled run:

| Layer | Path (observed) |
|---|---|
| **managed** (policy) | `/etc/claude-code/managed-settings.json` |
| **user** | `<config-home>/settings.json` |
| **project** | `<cwd>/.claude-local/settings.json` |
| **local** (project-local) | `<cwd>/.claude-local/settings.local.json` |

**Observation E1:** `--debug` logged
`Broken symlink or missing file encountered for settings.json at path: <path>` for each missing
layer, and *watched* the existing ones:
`Watching for changes in setting files <config-home>/settings.json, <cwd>/.claude-local/settings.json, <cwd>/.claude-local/settings.local.json`.
Fixture `fixtures/config/settings-layers.txt`.

**Managed dir.** Beyond the managed *settings file*, managed *content* resolves under
`/etc/claude-code/.claude-local/` — e.g. skills load from
`managed=/etc/claude-code/.claude-local/skills`. **Observation E1/E4:** the `Loading skills from:`
line names `managed=/etc/claude-code/.claude-local/skills, user=<config-home>/skills, project=[]`.
Fixture `fixtures/config/settings-layers.txt`.

**The `--debug` phrase "Broken symlink or missing file encountered"** is emitted for every
settings path that does not exist (even a plain missing file, not only a real broken symlink).
Recorded because conformance will see this string.

### 2.1 Relative precedence — **established** (#57)

**Observable key:** the resolved `model`. With the `ANTHROPIC_MODEL*` env vars **unset**, the model
the reference sends is the one a settings layer sets; the layer whose `model` wins names the
highest-precedence layer. (Note: with `ANTHROPIC_MODEL` set, the **env var overrides every settings
layer** — so precedence below is *within settings*, beneath env.)

Runs (a distinct `model` per layer), reading the request body's `model`:

| Layers present | Resolved `model` | Implies |
|---|---|---|
| user + project + local | `LOCAL` | **local > project, user** |
| user + project | `PROJECT` | **project > user** |
| user only | `USER` | — |
| project + `--settings '{"model":"CLI"}'` | `CLI` | **`--settings` > project** |

**Order (highest → lowest):** `--settings` (CLI) > **local** (`<cwd>/.claude-local/settings.local.json`) >
**project** (`<cwd>/.claude-local/settings.json`) > **user** (`<config-home>/settings.json`).
Above all of these, an **env var** (here `ANTHROPIC_MODEL`) wins.

**Not established:** the **managed** layer's position (its file `/etc/claude-code/managed-settings.json`
wasn't writable in the probe env), `--setting-sources` interaction, and merge semantics for keys
that **combine** rather than override (e.g. hook arrays, `permissions` lists). Do not extend this
order past the keys observed.

**Observation:** fixture `config/layer-precedence.json`.

---

## 3. Project root is **cwd only** — no ancestor walk

The **project** settings layer is read from `<cwd>/.claude-local/` and **only** `<cwd>`.

**Observation E5b:** cwd `/tmp/probe/top/sub` with an ancestor `/tmp/probe/top/.claude-local/settings.json`
present → the debug log looked **only** at `/tmp/probe/top/sub/.claude-local/settings.json` and
`…/settings.local.json`; the ancestor file was never mentioned. Fixture `fixtures/config/project-root-no-walk.txt`.

**Observation E5c:** same result with `/tmp/probe/gitr` a **git repository** and the settings file
at the git root `/tmp/probe/gitr/.claude-local/` while cwd was `/tmp/probe/gitr/a/b` → still only
`/tmp/probe/gitr/a/b/.claude-local/` was consulted. So the project root is **not** the git root —
it is the literal cwd. Fixture `fixtures/config/project-root-no-walk.txt`.

---

## 4. Legacy `.claude` is **not** read

Two legacy read-throughs one might expect from "`.claude-local` is the new `.claude`" are **not**
observed:

- **User legacy `~/.claude`.** Observed user content dir is `<config-home>/…` = `~/.claude-local`
  (E2, E4). No settings/skills/commands path under `~/.claude` appears in any debug log.
- **Project legacy `<cwd>/.claude/`.** **Observation E5a:** cwd `/tmp/probe/projE` containing a
  legacy `.claude/settings.json` (and no `.claude-local/`) → the debug log consulted
  `/tmp/probe/projE/.claude-local/settings.json` and `.settings.local.json` and **never**
  `.claude/settings.json`. The legacy file was ignored. Fixture `fixtures/config/legacy-claude-not-read.txt`.

**Consequence:** the reference reads `.claude-local` exclusively. Jack's planned *legacy
read-through* of `.claude-local`/`.claude` (plan §4.4) is a **superset** Jack adds; it is not
required to match the reference here. Recorded so implementers do not assume the reference has a
fallback it does not.

---

## 5. Directory layout created under the config home

A run against a fresh config home creates (observed, E1) at least:

```
<config-home>/
  .claude.json              # main config/state (written atomically: *.tmp.PID.TS -> rename)
  projects/<slug>/          # per-project session dirs; slug = cwd path with '/' -> '-'
  sessions/                 # session transcripts
  plugins/                  # known_marketplaces.json, installed_plugins.json, marketplaces/
  backups/                  # .claude.json.backup.<epoch-ms>
  debug/                    # <uuid>.txt + `latest` symlink to the newest
  agents/ commands/ output-styles/ hooks/   # (created lazily as resolved)
  history.jsonl             # (present in an established home)
  .credentials.json         # (present in an established home; mode 0600)
```

**Observation E1:** `find <config-home>` listing after a single `-p` run. Fixture
`fixtures/config/config-home-layout.txt`.

**.claude.json is written atomically** — the debug log shows a temp file
`<home>/.claude.json.tmp.<pid>.<ts>` being renamed to `<home>/.claude.json`. **Observation E1.**

**Project slug.** `/media/data/fun-noSync/tools/jack-wt/jack-spec` →
`projects/-media-data-fun-noSync-tools-jack-wt-jack-spec` (each `/` → `-`). **Observation E1.**

---

## 6. XDG locations

Beyond the config home, the run touched XDG dirs under `$HOME` (observed with
`HOME=/tmp/probe/homeB`, E2):

- `~/.cache/claude-cli-nodejs/<project-slug>/` — CLI cache.
- `~/.local/share/claude-local/` — XDG data dir (name **`claude-local`**).

Fixture `fixtures/config/config-home-layout.txt` records the reference-related `$HOME` paths
created (unrelated tooling dirs filtered out).

---

## 7. Launcher `.env` profiles (the `.env` in the issue title)

The reference is normally started by `run.sh`, which loads an **env profile file** before exec'ing
the entrypoint.

**Observation (run.sh consumes `--profile`):**
`probe-reference.sh --profile testprof --version` →
`Error: <reftree>/.env.testprof not found` on stderr, exit 1.

So: `run.sh --profile NAME` loads `<reftree>/.env.NAME`; the default profile (no `--profile`) is
`<reftree>/.env.profile` (the runs elsewhere succeed, so it exists). Fixture
`fixtures/config/env-profile-probe.txt`.

**Note (not reproduced):** the *contents* and *precedence* of the default `.env.profile` are not
pinned here — the file is launcher input outside the entrypoint. What is established is that the
launcher resolves `.env.<profile>`. Detecting that the launcher **avoids a bare `.env`** would
require reading `run.sh` (contract-in-dispute); recorded as **not reproduced**.

---

## 8. Environment variables observed in effect

From an inventory of the live environment in which the reference runs (values redacted; fixture
`fixtures/config/env-vars-present.txt`):

- **Wire/auth (Anthropic Messages):** `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
  `ANTHROPIC_MODEL`, `ANTHROPIC_SMALL_FAST_MODEL`, `ANTHROPIC_DEFAULT_{OPUS,SONNET,HAIKU}_MODEL`.
  `ANTHROPIC_BASE_URL`/token are what let a direct entrypoint run authenticate against the local
  gateway (E1 direct runs succeed). **Observation:** env dump + successful direct turns.
- **Config:** `CLAUDE_CONFIG_DIR` (see §1).
- **Fork/behaviour toggles (observed present):** `CLAUDE_CODE_*` (e.g. `CLAUDE_CODE_EFFORT_LEVEL`,
  `CLAUDE_CODE_MAX_CONTEXT_TOKENS`, `CLAUDE_CODE_SESSION_NAME`, `CLAUDE_CODE_MESSAGING_SOCKET`,
  `CLAUDE_CODE_MESSAGING_TOKEN`, `CLAUDE_CODE_ENTRYPOINT`, …), `CLAUDE_MEM_MODEL`.

**Not reproduced here:** the full env-var surface, the precedence between env vars and settings
layers, and the `settings.json` `env` block. The plan's `JACK_*`-with-`CLAUDE_*`/`ANTHROPIC_*`
fallback scheme is **Jack's target design** (plan §4.4), not reference behaviour — the reference
does not read `JACK_*` (the `JACK_*` vars in the environment are Jack's own launcher, not the
reference).

---

## 9. Messaging socket path

The entrypoint binds a UDS inbox: `[DEBUG] [uds] inbox bound at /tmp/claude-local-<uid>/<pid>.sock`.
**Observation E1.** (`--messaging-socket-path <path>` on the CLI overrides the default — its flag
is pinned in the CLI-surface spec; the override effect is not separately probed here.)

---

## 10. Open questions / not reproduced

- **Layer precedence** (§2.1) — the four layer *paths* are established; their **order** is not.
- **`--settings` / `--setting-sources` interaction** with the four layers — not probed.
- **`settings.json` schema** (which keys exist, their merge semantics) — a separate spec.
- **`~/.claude.json` vs `<config-home>/.claude.json`** — only the config-home file was observed;
  whether the fork also reads an upstream `~/.claude.json` is not established.
- **`.env.profile` contents / bare-`.env` avoidance** (§7) — not reproduced.
- **XDG full surface** — only `~/.cache/claude-cli-nodejs` and `~/.local/share` were observed.
