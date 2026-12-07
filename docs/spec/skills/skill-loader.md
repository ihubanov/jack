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

---

## 7. Jack's bundled skills — `board`, `team`, `peers`, `review`, `security-review` (#176, #302)

**Scope.** This section records **Jack's shipped tree**, not a reference capture. All five skills
are Jack-authored (classified OURS in the live fork diff, `docs/claude-local-inventory.md` §2) and
were re-authored in Jack's voice from Jack's OWN surfaces. Nothing here is a parity claim against the
reference's own board/team/peers/review commands, and no reference source was read.
`review` and `security-review` were added by #302 as the backing of the `/review` and
`/security-review` slash commands, whose bodies are the same skill text delivered to the model.

**The `/review` name is the skill's, not a built-in's (#519).** Until #519 the interactive
surface also had a built-in `/review` (the SAGE memory-review queue), and because the resolver
consults built-ins before skills, that built-in silently shadowed this skill. The built-in was
renamed `/review-queue`; `/review` now resolves only to the bundled `review` skill, so the row in
§7.2 is true. `crates/jack-cli/src/slash.rs::no_interactive_builtin_shadows_a_bundled_skill` keeps
the two name sets disjoint.

### 7.1 Where they ship (observed)

| Skill | Tracked body | Registration |
|---|---|---|
| `board` | `crates/jack-skills/bundled/board/SKILL.md` | `crates/jack-skills/src/bundled.rs` — the `BUNDLED` array |
| `team` | `crates/jack-skills/bundled/team/SKILL.md` | same |
| `peers` | `crates/jack-skills/bundled/peers/SKILL.md` | same |
| `review` | `crates/jack-skills/bundled/review/SKILL.md` | same |
| `security-review` | `crates/jack-skills/bundled/security-review/SKILL.md` | same |

Each entry is `BundledSkill { name, body }`, the body compiled in with `include_str!`. **None is
DECLARED-MISSING**: all five directories are tracked and all five are registered.
Jack has **no runtime extraction directory** — the `<tmp>/bundled-skills/<version>/<hash>/<skill>/`
mechanism observed for the reference in §6 does not exist here, because Jack's bundled layer carries
no companion files (and these five need none).

Exposure has two surfaces, both observed:

- **Accounting** — `jack --dump-skills [--json]` reports the compiled-in names under `bundled`
  (`crates/jack-cli/src/dump.rs`, `dump_skills`). `discover_bundled()` parses each body through the
  same `parse()` as an on-disk `SKILL.md`; `SkillSource::Bundled` is the **lowest** precedence and
  `discover_layers()` starts from it (`crates/jack-skills/src/lib.rs`).
- **Delivery** — `skills_section()` appends a `## Skills` **catalog** naming every discovered skill
  by name and description only (#502), and `session_facts::compose()` appends that to the system
  prompt (`crates/jack-cli/src/skills.rs`, `crates/jack-cli/src/session_facts.rs`).
  `--dump-system-prompt` prints the same composed bytes a turn sends, so a skill that renders there
  is a skill the model receives. The body is loaded **on demand** by the `Skill` tool, which
  returns it as the tool result for that turn. This follows the reference's observed progressive
  disclosure (§1.4 / §4). Before #502 Jack disclosed the body up front — a declared divergence,
  now removed. `ops/skills-advertised-gate.sh` asserts this surface against the shipped binary:
  every bundled skill and a planted on-disk probe must appear as a catalog line, and the probe's
  body must **not** appear in `--dump-system-prompt`.

### 7.2 Per-skill observed behaviour

Each row is what the shipped body tells the model, the Jack surface it names, and where that surface
is implemented.

| Skill | What the body instructs | Surface named | Implemented at |
|---|---|---|---|
| `board` | Treat the board as Jack's **local task store** (`<config-home>/tasks/local-tasks.json`), not SAGE memory: a task is a **row**, never deleted, moving by `status` (`planned` → `in_progress` → `done`, or `dropped`). Read with `sage_backlog` (the legacy name; it reads the local store); create/advance with `sage_task` (omit `memory_id` to create, pass `idempotency_key` when a retry must not create a second row; pass `memory_id` + a status to advance); recall/record mid-turn with `sage_turn`; reflect with `sage_reflect` (`dos`/`donts`, each one string, validator-gated). States the **empty-vs-broken** contract: a read that succeeded and found nothing is distinct from one that could not be made, and a failure must be reported, never "no tasks". Forbids a second task list on disk. | `sage_backlog`, `sage_task`, `sage_turn`, `sage_reflect` | `crates/jack-cli/src/sage.rs` — `sage_backlog`/`sage_task` served from `jack_tasks::LocalTaskStore` (#436); `sage_turn`/`sage_reflect` ride the SAGE wire, `sage_reflect` on the observed pre-validate + submit wire (#461); the `status` enum matches the skill's create/advance wording |
| `team` | You are one **named session** in a team. Send with the `SendMessage` tool, targeting a teammate's name or a `uds:` address; the receiver sees the sender's identity and can reply on the same channel. Keep your name stable; address one teammate at a time (no implicit broadcast); when coordinating, hand out self-contained work. Not for subagents or other machines. | `SendMessage` | `crates/jack-core/src/team.rs` — `SEND_MESSAGE_TOOL_NAME`, address parsing, `SendMessageRunner` over the file inbox |
| `peers` | Other Jack sessions on this machine publish a registry entry `sessions/<pid>.json` under the config home carrying `name` and `messagingSocketPath`; every live-pid entry is a peer. Message one with `SendMessage` to `uds:<messagingSocketPath>`; the peer may reply to the sender's advertised socket. A dead pid is not a peer; a live pid without a socket is listed but not addressable. | `SendMessage` + the peer registry fields | `crates/jack-cli/src/peer.rs` — `<config-home>/sessions/<pid>.json` with `messagingSocketPath`, and the `uds:<path>` transport |
| `review` | Review a change and report correctness findings by severity. The argument is the **target** — a path, a branch or commit range, or nothing for the working diff. Establish the actual bytes first (`git diff` plus `git diff --cached` when no target), and state the target in the first line. Rank findings **blocking** / **should-fix** / **nit**, each with `file:line`, the mechanism, and the smallest fix; a finding with no mechanism is dropped. Delegates the read-only lookups to `Explore` and the adversarial pass to `verification`, passing the diff as text (the Agent tool has no diff parameter). Reports, does not fix. | `Explore`, `verification` sub-agents; `git diff` | `crates/jack-skills/bundled/review/SKILL.md`; `/review` needs no separate command file — it resolves as a slash command through the `built-ins ∪ skills` resolver in `crates/jack-cli/src/interactive.rs`, over the layer that `crate::skills::discovered` builds (`crates/jack-cli/src/skills.rs`) |
| `security-review` | Same target convention as `review`, reviewed for security defects instead of correctness. Checklist: **secrets** (a pushed secret is compromised — blocking, fix is rotation), **injection** (shell/SQL/XSS/traversal; fix is a parameterised call or allowlist, not escaping), **permissions and trust boundaries**, **data exposure** in logs and artifacts, **destructive operations**. Each finding gives `file:line`, the concrete attack it enables, severity, and the smallest fix; an unproven category stays "worth checking", never a confirmed finding. Reports, does not exploit. | `Explore`, `verification` sub-agents; `git diff` | `crates/jack-skills/bundled/security-review/SKILL.md`; `/security-review` resolves by the same `built-ins ∪ skills` path as `review` |

**`board`'s contract is the implemented one.** The row that first shipped `board` recorded #185 as an
open defect (a process-local store answering an absent node as an empty board). The fix is now
**merged on main** — `fix(#185): route the kanban tools to the node; delete the process-local
KanbanStore` (`7e9c8068`) and `fix(#185): assert what the MODEL receives; announce the node on the
ordinary screen` (`7835b979`) — and is guarded by `crates/jack-cli/tests/sage_board.rs`. Since #436
`jack-cli/src/sage.rs` special-cases `sage_backlog`/`sage_task` onto Jack's local store (an
unreadable store is an error, never a silent empty board), while `sage_turn`/`sage_reflect` still
ride the SAGE node wire. Issue #185 remains board-open; closure is the architect's.

### 7.3 Placement — operator-ruled: **SHIP**

The operator ruled on 2026-10-13 (`1a37ce3`) that `board`, `team`, `peers` ship; recorded in
`docs/operator-decisions.md` and `docs/claude-local-inventory.md` §5. The tree matches the ruling:
all three are tracked and registered. That ruling predates `review`/`security-review`, which #302
added under the same classification (OURS, Jack-authored, no parity claim); they ship for the same
reason the other three do — the body is Jack's own text over Jack's own surfaces. This is **not
AWAITING a ruling** — the placement decision is the operator's and predates this examination.
`takeover`/`herdr-browser` are nice-to-have and `scaffold` is architect-ruled nice-to-have (§6);
none are in this section's scope.

### 7.4 Acceptance cases

Seven **active** `jack-internal` fixtures in `conformance/fixtures/skills/`, replayed by the
`conformance` CI job against the built binary:

| Fixture | Asserts |
|---|---|
| `bundled-board.meta.json` | the delivered system prompt lists `- board — Track work on Jack's task board` (name + description, no body) |
| `bundled-ci-watch.meta.json` | the delivered system prompt lists `- ci-watch — Watch a pushed branch's pipeline or CI run` |
| `bundled-team.meta.json` | the delivered system prompt lists `- team — Work as one named session in a team` |
| `bundled-peers.meta.json` | the delivered system prompt lists `- peers — Talk to the operator's other Jack sessions on this machine` |
| `bundled-review.meta.json` | the delivered system prompt lists `- review — Review a change` |
| `bundled-security-review.meta.json` | the delivered system prompt lists `- security-review — Security-review a change for secrets` |
| `bundled-skills-registered.meta.json` | `--dump-skills --json` reports exactly `"bundled":["board","ci-watch","peers","review","security-review","team"]` |

The catalog-only shape (#502) is additionally pinned by `crates/jack-cli/tests/skills_502.rs`,
which asserts a skill body is **absent** from `--dump-system-prompt` and **present** in the result
of `--invoke-tool Skill`, with a `--debug-file` line naming the invoked skill.

All seven run with a scratch config home and cwd, so the `bundled` layer is the only populated one.
They are **Jack-surface smoke cases**, not reference parity (`source: jack-internal`,
`captured_against_commit: n/a`). They verify **registration + delivery**; they do **not** verify that
`sage_backlog` reaches a live SAGE node, that `SendMessage` delivers to a real teammate, that a
peer socket answers, or that `/review` dispatches a real sub-agent — those belong to their own
subsystem tests (`crates/jack-cli/tests/sage_board.rs`, the `jack-core` team tests, the
peer/messaging tests, and the `crates/jack-cli/tests/slash_dispatch.rs` resolver cases).

### 7.5 Declared limits

- **No reference-side capture** of `board`/`team`/`peers` content, and none is claimed: the bodies
  are Jack's own re-authoring, so there is no reference behaviour to parity-check.
- **Delivery shape now matches the observed progressive disclosure** (§7.1, #502): Jack sends the
  name + description catalog up front and loads a body on demand with the `Skill` tool. Before
  #502 it sent every body up front — a declared divergence from the reference's summary-then-load
  shape (§4), now removed.
- The **content of each skill** is observed by reading the shipped `SKILL.md`; whether a model
  *follows* it is not observable here.
- `board`'s empty-vs-broken contract is established by the #185 fix and its integration test, not by
  a live SAGE round-trip in this lane.
- `team`'s `SendMessage` target syntax and `peers`' registry fields are established from the shipped
  implementations named in §7.2; the conformance cases assert only that the skill is listed in the
  catalog (#502), not that its body reaches a model.
