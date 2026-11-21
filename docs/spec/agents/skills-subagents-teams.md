# Spec: Skills, subagents, teams

**Issue:** #12 · **Role:** jack-tools · **Oracle:** the **running** reference CLI — never its source.

Everything below is behaviour **observed by execution**:

- the observed CLI **entrypoint** run directly, `node <reference-tree>/dist/cli.mjs --debug -p "…"`,
  with a controlled `CLAUDE_CONFIG_DIR` and cwd (the `run.sh` launcher suppresses stderr, so the
  entrypoint is the oracle for diagnostics — see `docs/spec/core/cli-surface.md` §7);
- the **capture gateway** (`conformance/tools/capture_gateway.py`) at `ANTHROPIC_BASE_URL`, which
  records the `POST /v1/messages` body — the model-facing **tool definitions**;
- the observed CLI's own `--debug` log, written to `<config-home>/debug/<session>.txt` (and
  `/debug/latest`).

Fixtures: `conformance/fixtures/agents/tools-agents.json`, `…/agents/startup-log.txt`.
Provenance: `docs/provenance.md`.

> The model-facing tool definitions named here also appear in the full tool table
> (`docs/spec/tools/tool-set.md`, issue #4, fixture `tools/tools.json`); this page is the
> agents-focused view. The team/peer transport is detailed in `docs/spec/peer/peering.md`.

---

## 1. Skills

### 1.1 Load paths and precedence

**Observation** (`agents/startup-log.txt`):

```
Loading skills from: managed=/etc/claude-code/.claude-local/skills, user=<config-home>/skills, project=[<cwd>/.claude-local/skills]
```

Skills load from three layers, in this order of precedence:

| Layer | Path |
|---|---|
| managed | `/etc/claude-code/.claude-local/skills` |
| user | `<config-home>/skills` (config home = `CLAUDE_CONFIG_DIR`, else `~/.claude-local`) |
| project | `<cwd>/.claude-local/skills` (**cwd only** — no ancestor/git-root walk; matches `config/config-resolution.md` §3) |

`project` is a **list** (multiple project roots are possible); it resolved to a single entry here.

### 1.2 Accounting: unconditional vs conditional, per source

**Observation** (`agents/startup-log.txt`): with one project skill present,

```
Loaded 1 unique skills (1 unconditional, 0 conditional, managed: 0, user: 0, project: 1, additional: 0, legacy commands: 0)
```

So skills are counted as **unconditional** vs **conditional** (a conditional skill is one gated
behind a condition — not exercised here), and broken down **per source** (managed / user / project
/ additional) plus a **`legacy commands`** bucket (the older commands-as-skills form).

### 1.3 Bundled inventory

**Observation** (`agents/startup-log.txt`):

```
getSkills returning: 1 skill dir commands, 0 plugin skills, 14 bundled skills, 1 builtin plugin skills
```

The observed CLI ships a built-in catalog — **14 bundled skills + 1 builtin plugin skill** here — plus
whatever is loaded from the directories above. `skill dir commands` is the category for
directory-loaded skills. Plugin-provided skills are counted separately (`getPluginSkills:
Processing N enabled plugins`, `Total plugin skills loaded: N`; 0 with no plugins).

### 1.4 Delivery to the model — attachment (progressive disclosure)

**Observation** (`agents/startup-log.txt`):

```
Sending 10 skills via attachment (initial, 10 total sent)
```

Skills are **not** dumped into the system prompt as one block; they are delivered to the model as
an **attachment**, sent incrementally (10 of the catalog here). This is the mechanism behind
progressive disclosure: the model sees a skill surface it can expand on demand.

### 1.5 The `Skill` tool

**Observation** (`agents/tools-agents.json`): the model-facing `Skill` tool —

| Field | Value |
|---|---|
| name | `Skill` |
| description | "Execute a skill within the main conversation …" |
| `input_schema.properties` | `skill` (string), `args` (string) |

The tool is the *invocation* path for a skill already surfaced via the attachment (§1.4).

### 1.6 Hot-reload

**Observation** (`agents/startup-log.txt`):

```
Watching for changes in skill/command directories: <cwd>/.claude-local/skills...
```

The skill (and command) directories are **watched** at runtime; adding/editing a skill is picked up
without a restart.

### 1.7 The disabling flag

`--disable-slash-commands` ("Disable all skills") is part of the CLI surface
(`docs/spec/core/cli-surface.md` §3). Its effect on this load path was **not** separately probed —
see §4.

---

## 2. Subagents

### 2.1 Agent definition search paths

**Observation** (`agents/startup-log.txt`): the startup scan searches, in order,

```
<config-home>/agents
/etc/claude-code/.claude-local/agents
```

(`Total plugin agents loaded: 0` completes the sequence.) So agent **definitions** load from the user
config home and a managed location — the same two-layer shape as skills (a project layer is not
present for agents in this build). `[STARTUP] Loading commands and agents...` /
`Commands and agents loaded in 0ms` bracket the scan.

*(Do not confuse `configureGlobalAgents` in the debug log — that is the **HTTP client/proxy agent**
setup, unrelated to subagents.)*

### 2.2 The `Agent` tool

**Observation** (`agents/tools-agents.json`): the model-facing `Agent` tool (the subagent launcher) —

| Param | Notes |
|---|---|
| `description` | short task description |
| `prompt` | the task |
| `subagent_type` | which agent type |
| `model` | model override for the subagent |
| `run_in_background` | boolean |
| `name` | the spawned agent's name — "Makes it addressable via `SendMessage({to: name})` while running." |
| `team_name` | the team the subagent joins |
| `mode` | permission mode for the subagent |
| `isolation` | enum `"worktree"` — run in an isolated git worktree |

`isolation: "worktree"` gives the subagent an isolated checkout so parallel work never collides —
the same worktree-isolation rule the Jack dev fleet relies on (plan §11).

**Jack's implementation (#397 — its own design; the parameter text above is observed, the mechanics
below are declared):** a spawn carrying `isolation: "worktree"` grows a checkout at
`<session cwd>/.jack/worktrees/<agent-id>` on its own branch (`jack-wt-<pid>-<agent-id>`),
and the child's **entire** tool runtime is rooted there — `Bash` cwd, `Read`/`Glob`/`Grep`,
the permission engine's workspace root, and the child's own `# Environment` trailer all name the
worktree, never the session's checkout. Two parallel editing workers therefore cannot switch each
other's branch or see each other's working tree. When the child ends, a clean checkout is removed
with its branch; one holding changes (edited, staged, or untracked files) is **kept** and named once
on stderr. A session whose cwd is not a git repository falls back to the shared cwd (fail-open: an
isolation request never refuses a spawn). The captured parameter text promises a **changed**
worktree's path and branch are folded into the result; that fold is **not implemented** — declared
gap, tracked on #397.

**The session uses the same convention (#431 T2-4).** The interactive `-w, --worktree [name]`
launch grows its checkout with the guard above — `<cwd>/.jack/worktrees/<name>` on
`jack-wt-<pid>-<name>` — and roots the whole **session** there, so a session and its children share
one convention. Two differences, both because the requester is the operator rather than a spawn:
it is not fail-open (a non-repository cwd, or a name that is not a single directory component, is
refused with exit 1 instead of falling back to the shared tree), and the kept-line names the owner
(`session worktree kept: …` vs `subagent worktree kept: …`).

**A name never resumes.** The captured description states the distinction twice: "Each Agent
invocation starts fresh — provide a complete task description", and "To continue a previously
spawned agent, use SendMessage with the agent's ID or name as the `to` field. The agent resumes
with its full context preserved." So a second `Agent` call carrying an existing `name` starts an
unrelated child (#420) — it is not a continuation, and a "done" in its report is *that* child's
work only. The result makes this visible: a named spawn prefixes its folded report with
`New agent "<name>" (spawn <id>) — a fresh agent, not a continuation of an earlier one`.

**Continuation is `SendMessage`** (§3.2). Jack keeps the named child with the conversation it ended
on, and `SendMessage {to: name}` runs it again with the new message appended, so it resumes with
its full context. The captured qualifier is *while running*; Jack continues a **finished**
foreground child — a background child runs in this process with no inbound mailbox, and that case is
not claimed. Both live launch paths advertise `SendMessage` (§3.2) and share one spawn registry,
so the continue path exists on `-p` and on an interactive session alike (#341).

#### 2.2.1 A foreground spawn that outlives its budget promotes itself (#576)

**Jack's own design — no reference behaviour was observed for the mechanics below.** What is
observed is only that the `Agent` tool carries a `run_in_background` boolean (§2.2) and that a call
without it returns the child's answer inline. Promotion is the seam between those two: a
**foreground** spawn that has not answered within the budget is neither abandoned nor restarted —
it is handed to the background dispatcher **where it stands**, the lead's turn ends without it, and
the report arrives later through the ordinary background-child channel, i.e. exactly the join a
`run_in_background` spawn uses. The run is never re-dispatched from its prompt: a fresh dispatch
would redo every tool call already made and discard the transcript accumulated so far, so the run
future itself is handed over and resumes at the await it had reached.

The lead is told two things at two different times, and both matter:

| When | What the lead receives |
|---|---|
| shortly after the spawn starts, child still running | a **"still running"** notice on its live observer |
| when the budget is crossed | a tool result carrying the **promoted marker** `[subagent moved to background]` |

The marker exists so the lead can tell "this child moved to the background" from "this child
answered" — the two call for opposite behaviour (wait for a report rather than read an answer, and
never redo the work). The promoted spawn stays visible as a running entry in the lead's spawn
registry for exactly as long as it runs, and the entry closes at the **join**, not when the lead's
turn returned. A promoted child that was later stopped by the child progress bound
(`child-progress-bound.md`) still delivers its PARTIAL findings: the boundary note is carried
**outside** the report in its own field and rendered **after** the lead-side fold, so a write-up
long enough to be cut cannot have the one line that marks it PARTIAL folded away.

**Operator overrides, in the same shape as the sibling `JACK_CHILD_MAX_WALL_SECS` /
`JACK_CHILD_MAX_TOOL_CALLS`** documented in `child-progress-bound.md` (and `JACK_READ_BUDGET`
before them), and declared on the feature's own page the same way: set either to a **positive
integer number of seconds** to change that threshold for the session.

| Variable | Default | What it bounds |
|---|---|---|
| `JACK_CHILD_PROMOTE_SECS` | `120` | how long a foreground spawn may stay in the foreground before it promotes |
| `JACK_CHILD_PROMOTE_HINT_SECS` | `2` | how long it may run before the lead is told it is still going |

The rules that matter to an operator, and they are deliberately asymmetric:

- **A malformed or zero override keeps the shipped default, so it can never disable the feature.**
  Unset, unparseable and `0` all fall back to the default rather than to "off" or to nothing.
  `0` is refused on purpose: a zero *promote* threshold would move **every** foreground call to the
  background on its first poll, which is a worse failure than a long wait. A typo must never be
  able to disarm or invert the behaviour.
- **A hint at or after the promote threshold is disabled, not fired.** A hint that would arrive at
  or after promotion *is* the promotion, so it is dropped rather than sent — the lead would
  otherwise be told two contradictory things about one run. This is deliberately the one case that
  does **not** fall back to the default: a hint larger than the promote budget asks for a heads-up
  that cannot arrive in time, so the hint is switched off while the promote value is still honoured.
  An unset or unparseable hint is a different case and keeps the shipped 2 s default (see above) —
  the rule there is "a value I could not read is not a setting", never "a typo disables the feature".
- **The two axes are independent**, so a bad hint leaves a good promote intact and vice versa.
- Values are read **per spawn**, so a change between runs takes effect on the next spawn rather than
  requiring a restart.

#### 2.2.2 A declared `model:` selects the child's route (#622)

An agent definition's frontmatter `model:` is a **standing pin**: it names the model that sub-agent
type runs on, whichever session spawns it. Before this it was parsed only to annotate the roster
row — the value was displayed and then dropped, so a pinned agent silently ran on the lead's model
unless the *call* happened to override it, and a call's choice is the lead model's per-call
decision rather than a pin.

The precedence is fixed and has exactly one implementation (`jack_core::spawn_model`, which both the
child's config and the refusal read):

| `Agent` call's `model` | definition's `model:` | child runs on |
|---|---|---|
| given | any | **the call's value** — a per-call override still wins |
| absent | given | **the definition's pin** |
| absent | absent | **the lead's model** — today's behaviour, unchanged |

This is rule 7 of `orchestration.md` ("model unset = follow the leader") read precisely: *unset*
means follow the lead, and an explicit value means do not. Nothing here introduces a default or a
hardcoded fallback model, which is the failure rule 7 exists to prevent.

**The model must be served by the session's own endpoint.** A child has no endpoint, credential or
base-URL surface of its own (out of scope for #622; a separate decision) — it reuses the session's
provider. So a pin is checked against that endpoint's own `GET {base_url}/v1/models`, resolved once
at launch, and an unserved name is a **named refusal at spawn**, before any child exists: the result
names the model, lists what is served, and tells the lead what to do. A silent fallback to the
lead's model is exactly what this removes — it is indistinguishable from a working pin, so the
operator only discovers it on the bill or on a missing capability.

Two cases are deliberately **not** refusals, and both matter:

- **No catalogue ⇒ no check.** An endpoint that advertises nothing, a launch that could not reach it,
  or a caller with no catalogue at all (an embedder, a stub factory, a test) knows nothing, and
  refusing every spawn on that basis would be a worse failure than the silence being fixed. The list
  is empty in exactly those cases and nothing is refused.
- **No pin ⇒ no check.** A spawn naming no model follows the lead, which the session has already
  proved works.

The catalogue request is **lazy**: it is issued only when some advertised agent actually declares a
`model:`, so a session with no pins pays nothing for this.

### 2.3 Subagent transcript records

Subagent turns are written to the session transcript as **sidechain** records, marked
`isSidechain: true` — `docs/spec/session/session-store.md` documents the `isSidechain` field but
explicitly marks the subagent/sidechain **record types as not yet reproduced**. The exact shape of
a subagent record is therefore **not pinned** here — see §4.

---

## 3. Teams and the teammate bus

### 3.1 Team tools

**Observation** (`agents/tools-agents.json`):

| Tool | Purpose | Params |
|---|---|---|
| `TeamCreate` | Create a team | `team_name`, `agent_type`, `description` |
| `TeamDelete` | Remove a team's dirs | `force` (boolean) |

`TeamDelete`'s own description states it removes `~/.claude-local/teams/{team-name}/` and the
matching task dir — i.e. **a team is a config-home directory** plus a task list.

### 3.2 Messaging an agent/session

**Observation** (`agents/tools-agents.json`):

| Tool | Purpose | Params |
|---|---|---|
| `SendMessage` | Message an agent/session | `to` (string), `message` (string **or** object), `summary` (string) |
| `ListPeers` | List other local sessions | `include_self` (boolean) |

`SendMessage.message` is a **union** (`anyOf`): a plain-text message, or a structured protocol
message (`shutdown_request`, `shutdown_response`, `plan_approval_response`) — see
`docs/spec/tools/tool-set.md` §2.1 and `peer/sendmessage-routing.json`.

**Routing** (`docs/spec/peer/peering.md` §4): `SendMessage` to a **teammate name** routes to a
**file-based team inbox** at `<config-home>/teams/<team>/inboxes/<name>.json`, **not** the raw UDS
peer socket. The sender defaults to `team-lead` when the session has no `--name`. So `SendMessage`
is an **agent/teammate-inbox** mechanism; raw cross-process messaging is a separate UDS layer.

**One exception: a name this session spawned** (§2.2). When the `Agent` tool ran a foreground child
with `name: "scout"`, `SendMessage {to: "scout"}` does not write the inbox — it runs that child
again with the message appended and returns its reply, which is the captured "resumes with its full
context preserved". The registry keeps the last eight named spawns; an older or never-spawned name
keeps the inbox route above untouched. This is a **declared divergence** in timing only: the capture
says a name is addressable *while running*, and Jack continues a *finished* foreground child.

### 3.3 Teammate mode

**Observation** (`agents/startup-log.txt`):

```
[TeammateModeSnapshot] Captured from config: auto
```

A **teammate mode** is read from config and defaults to `auto`. Its effect (when non-`auto`, and how
it gates team/background behaviour) was **not** probed — see §4.

### 3.4 The inbox socket

**Observation** (`agents/startup-log.txt`):

```
[uds] inbox bound at /tmp/claude-local-<uid>/<pid>.sock
```

Each session binds a UDS inbox at `/tmp/claude-local-<uid>/<pid>.sock` (0600) — the transport
`ListPeers`/peering operate on (`docs/spec/peer/peering.md` §1–§2).

---

## 4. Not reproduced / open questions

- **Conditional skills** — the condition form and how `conditional` skills are surfaced was not
  exercised (count was 0).
- **`--disable-slash-commands` effect** on the load path/surface was not probed.
- **Teammate mode `auto` semantics** and non-`auto` values were not probed.
- **`Agent` execution** — the `tool_use` → subagent-spawn → `tool_result` round-trip (and
  `run_in_background` behaviour) was not captured; the capture returned a text-only turn. This is the
  same gap as `docs/spec/tools/tool-set.md` §3 (tool *invocation* wire shape, issue #8).
- **Subagent (`isSidechain`) record shape** — subagent turns land as sidechain records (see §2.3),
  but the exact record shape is not reproduced (`docs/spec/session/session-store.md` marks it so).
- **Project-layer agent definitions** — only `user`/`managed` agent dirs were observed; whether a
  project `.claude-local/agents` is honoured was not established.

---

## 5. Observations index

| Observation | Fixture / evidence | Established by |
|---|---|---|
| Skill load paths + precedence (managed/user/project) | `agents/startup-log.txt` | reference `--debug` log, controlled config home |
| Skill accounting (unconditional/conditional, per-source, legacy commands) | `agents/startup-log.txt` | reference `--debug` log |
| Bundled inventory (14 bundled + 1 builtin plugin) | `agents/startup-log.txt` | reference `--debug` log |
| Skills delivered via attachment (progressive disclosure) | `agents/startup-log.txt` | reference `--debug` log |
| Skill/command dirs hot-reload watch | `agents/startup-log.txt` | reference `--debug` log |
| Agent definition search paths (user/managed) | `agents/startup-log.txt` | reference `--debug` log |
| `Agent` / `TeamCreate` / `TeamDelete` / `SendMessage` / `ListPeers` / `Skill` definitions | `agents/tools-agents.json` | capture gateway (`POST /v1/messages` body) |
| Teammate mode defaults to `auto` | `agents/startup-log.txt` | reference `--debug` log |
| Inbox UDS bind path | `agents/startup-log.txt` | reference `--debug` log |
| `SendMessage` → team inbox routing / layout | `peer/sendmessage-routing.json`, `peer/team-inbox.json` | peer probe (cross-ref `docs/spec/peer/peering.md`) |
