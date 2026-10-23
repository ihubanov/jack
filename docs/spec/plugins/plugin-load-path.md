# Spec: `--plugin-dir` — what a session-only plugin directory actually loads

**Area:** `plugins` · **Issues:** #158 (plugin discovery + load-path precedence), #172 (S10),
#282 (payload kinds beyond `agents/`)
**Status:** OBSERVED — every claim below is an execution of the running reference CLI
**Reference under test:** the pinned entrypoint `node dist/cli.mjs`, executed with
`CLAUDE_LOCAL_NO_AUTO_UPDATE=1` (prebuilt bundle; no reference source was read).
**Vintage caveat:** the running bundle reports `1.0.0-local (Claude Code)` — **no build stamp** — so
the running commit is not confirmable from the binary. `reference.lock` pins `g77c04285`; that pin is
named as the nominal vintage, and the caveat is the same one recorded in the #169/#170/#172 runtime
capture.
**Observation oracle:** individual launches through the fleet probe interlock (one at a time, scratch
`CLAUDE_CONFIG_DIR`, load average checked before/after), varying ONE input per launch.
**Fixtures:** `conformance/fixtures/plugins/plugin-dir-load-path.txt` (E1–E8, the `agents` roster and
the `agents` subcommand launches) and `conformance/fixtures/plugins/plugin-payload-kinds.txt`
(E9–E13, one payload kind per `-p` launch, observed from `--debug` startup accounting).

---

## 1. The flag, as the help text states it

```
--plugin-dir <path>   Load plugins from a directory for this session only
                      (repeatable: --plugin-dir A --plugin-dir B) (default: [])
```

**Observation:** `core/cli-help.txt` (committed help capture). Help text is a claim; §2 is the test
of it.

---

## 2. Established behaviour

### 2.1 The argument is ONE PLUGIN ROOT — not a directory of plugins

A plugin root is a directory with a manifest at `.claude-plugin/plugin.json` and payload directories
beside it (`agents/` was the payload exercised here):

```
plugroot/
  .claude-plugin/plugin.json    {"name": "dirplugin", ...}
  agents/dir-agent.md            frontmatter: name: dir-agent, model: inherit
```

`--plugin-dir plugroot agents` renders the plugin's agent in the roster:

```
Plugin agents:
  dirplugin:dir-agent · inherit
```

**Observation (E2).** The plugin **name in the roster comes from the manifest's `name`**
(`dirplugin`), and the agent is prefixed `<plugin>:<agent>`.

### 2.2 A parent directory containing plugin roots loads NOTHING

Passing a directory that *contains* `plugin-one/` and `plugin-two/` (each a valid plugin root)
produces the baseline roster — **no `Plugin agents:` group at all**, no error, exit 0:

```
6 active agents

Built-in agents:
  …
```

**Observation (E4).** In this shape there is **no recursive discovery**: the argument is not scanned
for plugin roots and no error is reported. This is the load-path precedence answer #158 needs:
nothing walks the tree in the tested shape (see §4 for what remains unestablished and §5 for the
candidate-defect note).

### 2.3 The flag is repeatable; each occurrence is one plugin root

`--plugin-dir p1 --plugin-dir p2 agents` loads both:

```
8 active agents

Plugin agents:
  plugin-one:agent-one · inherit
  plugin-two:agent-two · inherit
```

**Observation (E3).** Two occurrences, two plugins, `8` active agents (6 built-in + 2). The two
entries appeared in the order the arguments were given (single observation).

### 2.4 It registers nothing persistently

After the runs the scratch config home held only `.claude.json` and `backups/` — **no
`plugins/known_marketplaces.json`, no `plugins/installed_plugins.json`, no `plugins/cache/`**. This
is what "for this session only" means mechanically: the directory is a load-time input, not an
install.

**Observation (E5).** Nothing the flag loads can be read back by a later session that does not pass
the flag again.

### 2.5 Roster rendering contract

With plugins loaded, the roster gains a `Plugin agents:` group **above** `Built-in agents:`, each line
`<plugin>:<agent> · <model>`, and the header count includes the plugin agents (`6` baseline → `7`
with one, `8` with two). The model column is the agent frontmatter's `model:` value (`inherit` here).

**Observations (E1, E2, E3).** The empty-config baseline shows built-ins only, matching the earlier
#169 capture's "group lines are config-gated" note.

### 2.6 Name collisions neither shadow nor fail — the plugin name is a namespace

The remaining #158 question was *which entry wins* when two agents share a name. In the roster the
question does not arise: **a plugin agent's addressable name always carries the plugin name**, so
an agent name alone never identifies a plugin agent. Both collision shapes were launched:

**Plugin agent vs built-in (E7).** A plugin root declaring an agent named `Explore` — the same name
as a built-in — produces:

```
7 active agents

Plugin agents:
  collide:Explore · sonnet

Built-in agents:
  …
  Explore · haiku
  …
```

**Cross-plugin (E8).** Two roots each declaring an agent named `dup`, under different plugin names
and with different `model:` values so the entries are distinguishable:

```
8 active agents

Plugin agents:
  plugA:dup · haiku
  plugB:dup · sonnet

Built-in agents:
  …
```

**Observations (E7, E8).** In both shapes the roster lists **both** entries, the header count
includes both (`7` = 6 + 1; `8` = 6 + 2), exit is `0`, and stderr is empty. Nothing is shadowed,
replaced, de-duplicated, or rejected, and the built-in keeps its plain `Explore` row. Within the
plugin group the entries follow `--plugin-dir` argument order (E8: `plugA` then `plugB`),
consistent with E3/E6.

**The precedence answer is namespace disjointness, not an ordering.** "Which wins" has no answer
because there is no collision left to resolve: `collide:Explore` and `Explore` are different names,
as are `plugA:dup` and `plugB:dup`. An implementation must not introduce a precedence rule here —
doing so would make one of the two entries unaddressable.

### 2.7 The same root supplies `skills/`, `commands/` and `output-styles/` — one counter each

Four launches, one payload kind per root, everything else identical (E9 baseline, E10–E11, E13;
fixture `plugin-payload-kinds.txt`). Each kind loads from its **default directory under the root**
and is counted on its own startup line:

| Payload dir | Debug accounting under `--plugin-dir <root>` | Increment vs E9 baseline |
|---|---|---|
| `skills/<name>/SKILL.md` | `Checking plugin <p>: skillsPath=exists…` → `Loaded 1 skills from plugin <p> default directory` | `Total plugin skills loaded: 0 → 1`; `getSkills returning: …, 0 → 1 plugin skills, …` |
| `commands/*.md` | `Loaded 1 commands from plugin <p> default directory` | `Total plugin commands loaded: 0 → 1` |
| `output-styles/*.md` | `Loaded 1 output styles from plugin <p> default directory` | `Total plugin output styles loaded: 0 → 1` |
| `hooks/hooks.json` | `Loaded hooks from standard location for plugin <p>: <root>/hooks/hooks.json` → `Loading hooks from plugin: <p>` | `Registered 0 → 2 hooks from 1 plugins` (§2.8) |

**Observations (E9–E11, E13).** The baseline launch (no `--plugin-dir`) reports `0` on all four
counters, so each increment is attributable to the payload, not the flag's mere presence. The kinds
are **independent**: the commands-only root reports `Total plugin skills loaded: 0` while its command
loads (E11), and the skills-only root reports `Total plugin commands loaded: 0` (E10). `skillsPath=none`
on E11/E12/E13 states only that the root has no `skills/` directory — it is not a plugin-level
failure line.

**Rendering of names (E10, E11).** A loaded skill and a loaded command each print a namespaced display
name with the bare name as the user-facing name:

```
Skill prompt: showing "skillplug:probe-skill" (userFacingName="probe-skill")
Skill prompt: showing "cmdplug:probe-cmd" (userFacingName="probe-cmd")
```

That is the same `<plugin>:<name>` shape §2.5 observed in the agent roster. Whether a bare
`/probe-cmd` *invokes* a plugin command — or only `/cmdplug:probe-cmd` does — is **not observed**
(§4).

### 2.8 Plugin hooks are registered and fire

`hooks/hooks.json` under the root is the plugin's standard hook location. One root declaring two event
entries (`SessionStart`, `UserPromptSubmit`, each one `command` hook) produced:

```
Loaded hooks from standard location for plugin hookplug: <root>/roots/hookplug/hooks/hooks.json
Loading hooks from plugin: hookplug
Registered 2 hooks from 1 plugins
```

and both hooks **fired** in the same `-p` launch: their commands appended to a file outside the config
home (`SESSIONSTART-FIRED`, then `USERPROMPT-FIRED`), exit 0. The plain-text hook output was accepted,
with one line per firing:

```
Hook output does not start with {, treating as plain text
```

**Observation (E12).** A session plugin's hooks are not just parsed — they execute. `Registered 2
hooks` is the count of the two declared event entries here; whether that counter counts entries or
distinct event names is **not discriminated** by this capture (both entries used different event
names). The hook schema beyond `type: "command"`, blocking/exit-code semantics, and JSON hook output
are **not probed** (§4).

---

## 3. What an implementation must match

To reproduce the observation:

1. Parse `--plugin-dir` as **repeatable**, each value an independent plugin root.
2. Read `<root>/.claude-plugin/plugin.json`; the plugin name is its `name`.
3. Load payload directories under the root: `agents/*.md` (§2.1–§2.6), `skills/<name>/SKILL.md`,
   `commands/*.md`, `output-styles/*.md`, and `hooks/hooks.json` (§2.7–§2.8). Each kind loads
   independently and is counted in its own surface; a root without a given directory is not an
   error.
4. Load each named root only — in the tested shape, a parent directory of roots loads nothing.
5. Treat the flag as session-scoped: write no marketplace/install record into the config home.
6. In the agent roster: `Plugin agents:` group first, `<plugin>:<agent> · <model>`, count includes
   plugin agents.
7. On a name collision — with a built-in, or between two plugin roots — list **both** entries.
   Never shadow, replace, de-duplicate, or reject; the plugin name prefix keeps them distinct.

---

## 4. Non-coverage (not established)

- **Namespacing and dispatch for non-agent kinds** — §2.7 observes the rendered names
  (`<plugin>:<name>` display, bare `userFacingName`), but not which spelling *invokes* a plugin skill
  or command, nor what happens when a plugin skill/command/hook shares a name with a built-in or with
  another root. The §2.6 namespace answer is an **agent-roster** result and is not generalised here.
- **Payload directory shape** — one flat directory per kind was probed (one skill dir, one command
  file, one style file, the standard `hooks/hooks.json`). Subdirectories, multiple skills per root,
  and alternative manifest declarations (e.g. a `skillsPath` list) are **not established**.
- **Hook semantics beyond registration/firing** — the `hooks.json` schema beyond
  `{"hooks":{"<Event>":[{"hooks":[{"type":"command","command":"…"}]}]}}`, blocking vs non-blocking
  behaviour, exit-code handling, and JSON hook output are **not probed**. Whether `Registered N
  hooks` counts declared entries or distinct event names is **not discriminated** by E12.
- **Output-style selection and effect** — that the style is *loaded and counted* (§2.7) is observed;
  whether it can be selected (config `outputStyle`, `/output-style`) and which surface it changes are
  **not observed**.
- **Manifest validation** — a missing or malformed `.claude-plugin/plugin.json` was not probed; the
  refusal/ignore behaviour is unknown.
- **Duplicate PLUGIN names** — E8 varies the *agent* name under two *distinct* plugin names, which
  is why both rows fit. Two roots whose `plugin.json` declare the **same `name`** were not probed;
  that is the case where the prefix itself collides, and it is the residual precedence question —
  not the agent-name collision §2.6 settles.
- **Collision against an installed marketplace plugin** — §2.6 exercises the built-in and the
  `--plugin-dir`-vs-`--plugin-dir` shapes. A session plugin colliding with a plugin loaded from an
  installed marketplace was not probed.
- **Dispatch resolution** — §2.6 observes the ROSTER (`agents`), not dispatch. Whether a request
  naming a bare `Explore` reaches the built-in or the plugin agent is **not observed**; that the
  plugin agent is addressable as `collide:Explore` and the built-in as `Explore` is an inference
  from the rendered names, not a measured selection.
- **Recursion beyond the tested shape** — E4 establishes that ONE parent directory containing two
  valid roots loads nothing. Whether any other shape is walked (different depth, a manifest at the
  parent, mixed layouts) is **unestablished, not established-absent**.
- **Ordering** — plugin-group ordering matched argument order in one run; stability is not
  established.
- **Interactive session** — every launch was a single subcommand (`agents`); behaviour inside the
  TUI is not covered here.
- **Dedup with `enabledPlugins`** — whether a session plugin honours a config-level enable/disable is
  not established.

---

## 5. Notes — candidate upstream defect (recorded, not ruled)

The help advertises "Load plugins from a **directory**", but E4 shows the argument is **not scanned**:
a directory holding two valid plugin roots loads nothing, silently (exit 0, no error). A plain reading
of the help text would load both. Recorded here as a **candidate upstream defect**.

This is **not** a ruling, **not** a Jack requirement, and **not** something Jack must fix. §3's
contract states the *observed* load path; whether a directory scan is desirable is for the
architect/operator, not this page. Do not read this note as "should".

---

## 6. Revision

2026-10-23 — §2.7–§2.8 added (#282): the payload kinds beyond `agents/` that the page previously
declared unestablished are now observed. `skills/`, `commands/`, `output-styles/` and `hooks/` all
load from the same `--plugin-dir` root, each counted on its own startup line (E9–E11, E13); plugin
hooks register **and fire** (E12). The §4 residuals were narrowed to namespacing/dispatch, payload
directory shape, hook semantics beyond firing, and output-style selection. This is an observation
page — it makes **no implementation claim**; the Jack slice for these kinds stays with the tools lane.

2026-10-21 — §2.6 added: name-collision precedence answered for the two shapes that were open
(E7 plugin-vs-built-in, E8 cross-plugin). The answer is namespace disjointness rather than an
ordering; the residual question is duplicate `plugin.json` names, and dispatch selection is
declared unobserved rather than inferred.

2026-10-20 — first observation of `--plugin-dir` behaviour. Earlier captures pinned only the flag's
help text (`core/cli-help.txt`) and the *installed-marketplace* plugin path (the #169/#170/#172
runtime capture's `plugins/cache` + `installed_plugins.json` setup tree). This page covers the
load-path form the help advertises, which had no behavioural capture.
