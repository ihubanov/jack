# Spec: `--plugin-dir` — what a session-only plugin directory actually loads

**Area:** `plugins` · **Issues:** #158 (plugin discovery + load-path precedence), #172 (S10)
**Status:** OBSERVED — every claim below is an execution of the running reference CLI
**Reference under test:** the pinned entrypoint `node dist/cli.mjs`, executed with
`CLAUDE_LOCAL_NO_AUTO_UPDATE=1` (prebuilt bundle; no reference source was read).
**Vintage caveat:** the running bundle reports `1.0.0-local (Claude Code)` — **no build stamp** — so
the running commit is not confirmable from the binary. `reference.lock` pins `g77c04285`; that pin is
named as the nominal vintage, and the caveat is the same one recorded in the #169/#170/#172 runtime
capture.
**Observation oracle:** four launches through the fleet probe interlock (one at a time, scratch
`CLAUDE_CONFIG_DIR`, load average checked before/after), varying ONE input per launch.
**Fixture:** `conformance/fixtures/plugins/plugin-dir-load-path.txt` (E1–E5).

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

---

## 3. What an implementation must match

To reproduce the observation:

1. Parse `--plugin-dir` as **repeatable**, each value an independent plugin root.
2. Read `<root>/.claude-plugin/plugin.json`; the plugin name is its `name`.
3. Load payload directories under the root (`agents/` observed; other payload kinds **not
   established** — §4).
4. Load each named root only — in the tested shape, a parent directory of roots loads nothing.
5. Treat the flag as session-scoped: write no marketplace/install record into the config home.
6. In the agent roster: `Plugin agents:` group first, `<plugin>:<agent> · <model>`, count includes
   plugin agents.

---

## 4. Non-coverage (not established)

- **Other payload kinds** — only `agents/` was exercised. Whether `skills/`, `commands/`, `hooks/`,
  `output-styles/` load from the same root is **not established**.
- **Manifest validation** — a missing or malformed `.claude-plugin/plugin.json` was not probed; the
  refusal/ignore behaviour is unknown.
- **Name collisions** — two plugin roots declaring the same `name`, or a `--plugin-dir` plugin
  colliding with an installed marketplace plugin, was not probed.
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

2026-10-20 — first observation of `--plugin-dir` behaviour. Earlier captures pinned only the flag's
help text (`core/cli-help.txt`) and the *installed-marketplace* plugin path (the #169/#170/#172
runtime capture's `plugins/cache` + `installed_plugins.json` setup tree). This page covers the
load-path form the help advertises, which had no behavioural capture.
