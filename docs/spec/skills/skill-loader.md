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
