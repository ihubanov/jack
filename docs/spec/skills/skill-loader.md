# Spec: Skill loader — discovery, frontmatter, malformed handling

**Area:** `area::skills` · **Issue:** #67 (feeds) · **Status:** M4 observation
**Reference under test:** `claude-local` @ `77c0428`
**Oracle:** the observed CLI entrypoint `dist/cli.mjs --debug`, controlled `CLAUDE_CONFIG_DIR` +
cwd; the skill accounting prints to `<config-home>/debug/latest` — no source read.
Fixture: `skills/skill-loader.json`. Load-path/accounting context: `docs/spec/agents/skills-subagents-teams.md` §1.

---

## 1. Discovery layout

- Skills load from the **managed / user / project** skills dirs (observed in #12:
  `Loading skills from: managed=/etc/claude-code/.claude-local/skills, user=<config-home>/skills, project=<cwd>/.claude-local/skills`).
- **One skill per `<dir>/SKILL.md`** — a probe placed `good/`, `nofm/`, `unterm/` under
  `<config-home>/skills/`, each with a `SKILL.md`, and all were counted (§3).

**Observation:** `Loading skills from:` + the counts below.

---

## 2. `SKILL.md` frontmatter

The valid form is a `---`-fenced YAML block at the top of `SKILL.md` with at least **`name`** and
**`description`**:

```
---
name: good-skill
description: A valid skill.
---

# body
```

**Not established:** the full field set beyond `name`/`description`, and whether `name` must match
the directory name (name source on a conflict).

---

## 3. Malformed frontmatter — **NOT skipped** *(#67 acceptance hinge)*

**Observation:** a user skills dir containing **three** `SKILL.md` files —
(a) a **valid** one, (b) one with **no frontmatter** (a bare `# heading`), (c) one with
**unterminated** frontmatter (opening `---` never closed) — produced:

```
Loaded 3 unique skills (3 unconditional, 0 conditional, managed: 0, user: 3, project: 0, additional: 0, legacy commands: 0)
getSkills returning: 3 skill dir commands, 0 plugin skills, 14 bundled skills, 1 builtin plugin skills
```

**All three were loaded.** No `malformed` / `skip` / `warning` line appeared in the `--debug` log.

**Consequence for Jack:** the observed CLI **tolerates** malformed/absent frontmatter — it **loads the
skill rather than skipping it with a warning**. So a "malformed → skip + warn" policy **diverges**.
If Jack wants to skip, it must be recorded as an **explicit divergence**, not as parity.

**Not established:** whether **any** malformed case causes a skip (e.g. invalid YAML *syntax*, a
non-`key: value` line, or a file that isn't `SKILL.md`); and what `name` a frontmatter-less skill
gets. Only (b)/(c) above were probed — both loaded.

---

## 4. Delivery to the model

Skills reach the model as an **incremental attachment** — `Sending 13 skills via attachment
(initial, 13 total sent)` (14 bundled + 1 builtin plugin − overhead + the loaded dir skills). See
`agents/skills-subagents-teams.md` §1.4.

---

## 5. Not reproduced / open questions

- **Frontmatter field set** beyond `name`/`description`.
- **`name` source on conflict** (frontmatter vs dir name) — not observed.
- **Any malformed case that IS skipped** — none found among (b)/(c); invalid-YAML-syntax and
  non-`key: value` lines were **not** probed separately.
- **Conflict resolution when the same skill name exists in two layers.**
- **`--disable-slash-commands`** effect on the load path (flagged in the agents spec §1.7).

---

## 6. Bundled skills can carry companion files — `scaffold` (#176)

**Observation** (capture gateway, `POST /v1/messages` body, issue #176; reference
`1.0.0-local+ge737d8bf8.20261020`):

A bundled skill is **not** always a bare `SKILL.md`. Invoking `/scaffold` delivered a command body
whose **first line is a base-directory pointer**, and the skill's own text tells the model to run a
companion script found there:

```
Base directory for this skill: /tmp/claude-0/bundled-skills/1.0.0-local+ge737d8bf8.20261020/f0615ea887add391394ef11c2b210cfc/scaffold

# Scaffold a claude-local agent / skill / command / hook
Use the bundled `scaffold.sh` in the base directory shown above. It writes to
the project's `.claude-local/` with valid YAML frontmatter and the correct layout …
```

So the bundled layer is **extracted to disk at runtime** — one directory per skill, under a key of
`<uid-tmp>/claude-0/bundled-skills/<version>/<content-hash>/<skill>/`. The key carries the
**reference version** *and* a **per-skill content hash** (`f0615ea8…`), and the extraction persisted
for the process lifetime. The `scaffold` directory held **two** files: `SKILL.md` (delivered inline
as the command body) and a companion **`scaffold.sh`** (3694 bytes, mode `0600`) — the script the
model is told to `bash`.

**Why this matters for Jack:** Jack's own `bundled` layer (`crate jack-skills`) is **`SKILL.md`-only**
— each `BundledSkill` is a compiled-in `body: &str` (`include_str!`) with no notion of a sibling
file. A skill that points at a companion script **cannot be expressed in that layer as it stands**.

### 6.1 What `scaffold` does (observed)

The skill is a thin wrapper: it decides a **kind** (agent / skill / command / hook), a kebab-case
**name**, and a **description**, runs the bundled `scaffold.sh` to write a **valid stub** with YAML
frontmatter at a fixed path, and the model then fills in the TODO body ("the scaffolder only creates
a valid stub — you must author the substance"):

| Kind | Stub path (claude-local) |
|---|---|
| agent | `.claude-local/agents/<name>.md` (frontmatter `name`, `description`, optional `tools`/`model`) |
| skill | `.claude-local/skills/<name>/SKILL.md` (directory form — required) |
| command | `.claude-local/commands/<name>.md` |
| hook | `.claude-local/hooks/<name>.sh` + prints the `settings.json` entry to wire it |

`--global` writes into `~/.claude-local/` instead of the project. The skill also asserts a layout
rule — *"NEVER write them under `.claude/`"* (the observed CLI ignores that directory).

### 6.2 Placement — **architect-ruled: nice-to-have** (2026-10-20)

`scaffold` is **claude-local-config-bound**: every path it writes, the `/agents` surface it names,
the branding in its description, and its companion `scaffold.sh` are claude-local's. Unlike
`board`/`team`/`peers` — thin skills over a Jack mechanism that exists or is planned — shipping
`scaffold` in Jack needs **two things it lacks today**: (a) a **companion-file mechanism** in the
`bundled` layer, and (b) a **re-authored `scaffold.sh`** writing Jack's own paths. It is a
**convenience** authoring helper, not a surface backing a subsystem — the same character as the
**nice-to-have** `takeover`/`herdr-browser`. **Ruling (jack-architect, 2026-10-20): nice-to-have** —
not ship, not missing; the blocker is the companion-file mechanism, not the content. The operator
**ship-option** is a separate, still-open call: promotable to *ship* only if the operator wants the
authoring convenience (all four target kinds exist in Jack).

### 6.3 Not established

- Whether **every** bundled skill is extracted to disk, or only those carrying companion files.
- What the **content hash** (`f0615ea8…`) is computed over, and whether it is stable across builds.
- The **on-disk `scaffold.sh` bytes** were **not read** (clean-room discipline — the reference's own
  asset); only its existence, size, and mode were observed. Everything above is the *observed*
  behaviour of the skill, not a transcription of its implementation.
