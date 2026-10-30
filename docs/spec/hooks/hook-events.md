# Spec: Hook events & payloads

**Area:** `area::hooks` · **Issue:** #6 · **Status:** M0 observation
**Reference under test:** `claude-local` @ `77c0428` (see `docs/spec/core/cli-surface.md` §8)
**Oracle:** the observed CLI entrypoint `dist/cli.mjs`, executed directly, with **command hooks**
configured in a settings file passed via `--settings <file>`. Each hook command reads the event
JSON on **stdin** and appends it to a log, capturing the exact bytes the CLI delivers.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. Fixtures in `conformance/fixtures/hooks/`.

---

## 1. Configuration schema

Hooks are declared under the top-level **`hooks`** key of a settings file:

```json
{
  "hooks": {
    "<EventName>": [
      { "hooks": [ { "type": "command", "command": "<shell command>", "timeout": <seconds?> } ] }
    ]
  }
}
```

- The outer array element is the **matcher container** (`{ "hooks": [ … ] }`); a `matcher` key for
  tool-scoped events is not exercised here.
- Each inner entry is a hook: `type: "command"`, a `command` string, and an optional `timeout`
  (seconds).
- A **command hook receives the event payload as JSON on stdin**.

**Observation:** read-only inspection of a live `settings.json`, whose `hooks` block holds
`SessionStart` → `register.sh` (`timeout: 10`) and `SessionEnd` → `deregister.sh` (`timeout: 8`).
Fixture `hooks/hooks-config-schema.json`.

---

## 2. Events that fire (and their order)

For a one-tool `-p` turn (`Use the Bash tool to run exactly: echo hook6…`), six events fired, in
this order:

```
SessionStart → UserPromptSubmit → PreToolUse → PostToolUse → Stop → SessionEnd
```

**Observation:** each event's payload was delivered to its command hook's stdin (fixture
`hooks/hook-payloads.json`). Configured-but-not-fired in the same run: `Notification`,
`SubagentStop`, `PreCompact` — no matching trigger occurred, and their presence in the config did
not prevent the others from firing. (The `SubagentStop` entry is a stale M0 artifact, corrected by
a later capture — see §2.1.)

**`SubagentStart` (observed, #174):** a run whose one turn issued a single **`Agent` tool call**
(spawning a child) fired **`SubagentStart`** on the spawn and **`SubagentStop`** on the child's
completion (§3.1). `SubagentStart` is the **10th** event — so it is not in the one-tool order
above (that run spawned no subagent), and it did not appear in `hook-payloads.json`.

### 2.1 Firing status — what the reference was observed to do

Per event, whether the **reference** was observed to fire it, and where that observation lives.
Both fixtures below were captured against the **same** reference commit
(`77c04285d2e48c3cc1f7aa08d6bd65918097e9d8`), so the table is not comparing across versions.

| Event | Observed firing? | Evidence |
|---|---|---|
| `SessionStart` | **fired** | `hooks/hook-payloads.json` → `events_fired.SessionStart`; corroborated by `session_start_control` in `hooks/subagent-start.json` (the #174 run) |
| `UserPromptSubmit` | **fired** | `hooks/hook-payloads.json` → `events_fired.UserPromptSubmit` |
| `PreToolUse` | **fired** | `hooks/hook-payloads.json` → `events_fired.PreToolUse` |
| `PostToolUse` | **fired** | `hooks/hook-payloads.json` → `events_fired.PostToolUse` |
| `Stop` | **fired** | `hooks/hook-payloads.json` → `events_fired.Stop` |
| `SessionEnd` | **fired** | `hooks/hook-payloads.json` → `events_fired.SessionEnd`; corroborated by `session_end_control` in `hooks/subagent-start.json` |
| `SubagentStart` | **fired** | `hooks/subagent-start.json` → `events_fired.SubagentStart` (raw stdin bytes) |
| `SubagentStop` | **fired** | `hooks/subagent-start.json` → `events_fired.SubagentStop` (raw stdin bytes) — see the stale-list note below |
| `Notification` | **not observed** | no payload and no firing record in either fixture — declared **non-coverage**, not asserted |
| `PreCompact` | **not observed** | same: no payload and no firing record in either fixture — declared **non-coverage**, not asserted |

**Stale-list note (the fixture is not edited).** `hooks/hook-payloads.json` carries
`events_configured_but_not_fired: ["Notification", "SubagentStop", "PreCompact"]`. **This list
predates the subagent-start capture; `SubagentStop`'s firing is recorded there**
(`hooks/subagent-start.json`, same run family, same captured commit). It was configured in the M0
one-tool run, which spawned no subagent, so that run honestly never fired it. The same fixture's
`firing_conditions` prose restates the same set — that is the same stale statement echoed, not
independent evidence. The field is deliberately left as captured: a capture fixture is evidence of
the run that produced it, not a mutable summary.

**What "configured" does and does not prove.** All three of `Notification`, `SubagentStop`,
`PreCompact` were accepted as `hooks` keys by the reference, and the other events still fired. That
establishes schema acceptance only. For `Notification` and `PreCompact` there is **no observed
firing in either fixture**, so their firing and their payload field sets are declared
**non-coverage**, not asserted — §7 lists their field sets as unknown.

**Axis separation.** This page records only what the **reference** was observed to do; those rows
are stable. Jack's implementation status is a **separate axis**: whether Jack's hook bus fires each
event from the turn loop is declared by core under **#256**, not here. A Jack change that begins
firing a listed event (or stops) does not change any row in this table, and nothing in this table
claims that Jack fires an event merely because the reference did.

### 2.2 Batch 1 (H-11) — five events, artifact-scoped

**Artifact:** `1.0.0-local+gb2309bcde.dirty.20261022`, read from the `system`/`init` line of each
run. **Unattributable to a commit:** the tree that produced this artifact was dirty, so no row in
this subsection can be pinned to a source revision. Each **positive** row carries a
re-measure-against-clean-build item; these rows are evidence, not closure.

**Launch conditions.** Scratch `HOME` and `CLAUDE_CONFIG_DIR`; a scripted local Messages gateway;
the fleet `probe-run` interlock; load average at start 3.2 (first attempt, voided), then 2.80
(Batch 1) and 2.97 (Batch 1b). Invocation:
`-p "<prompt>" --settings <file> --permission-mode default --output-format stream-json --verbose
--include-hook-events`. Every command hook appended its raw stdin to a per-event file; the
stream's `system`/`hook_started` and `hook_response` records were read as the second witness.

**Voided attempt, and why it is recorded.** The first attempt is not used as evidence: its gateway
replayed one assistant `message.id` on every turn, so the history never grew and the turn loop
repeated a single tool call; and its settings file carried event keys the artifact discards
(§2.3). Its load average is quoted only because the batch header asks for it.

**Clean-room refusal, verbatim.** The dirty set could not be measured. These commands were
refused:

```
git -C /media/data/fun-noSync/tools/claude-local status --porcelain
git -C /media/data/fun-noSync/tools/claude-local diff | sha256sum
```

with the guard's own reply:

```
Clean-room guard: this command reads the reference source tree, which is blocked. RUN the
reference CLI (e.g. probe-reference.sh --version) and capture behavior instead. See plan §2.6.
```

A direct read of the same tree returned:

```
Clean-room guard: reading /media/data/fun-noSync/tools/claude-local is blocked
(Anthropic-derived source). RUN the reference and capture behavior as a fixture instead —
see the write-spec skill.
```

No workaround was attempted; the observation therefore runs against the dirty artifact above.

**Acceptance canary.** `SessionStart` was configured in the same settings file as every row below
and fired in every run used as evidence. A hooks block the artifact does not accept produces no
`SessionStart` at all (§2.3), so the canary separates "the event did not fire" from "the
configuration was discarded".

| Event | Observation on artifact `…+gb2309bcde.dirty.20261022` | Evidence |
|---|---|---|
| `InstructionsLoaded` | **fired** — positive, first observation | stdin payload below; `hook_started`/`hook_response` `InstructionsLoaded` in the stream |
| `PostToolUseFailure` | **fired** when a tool executed and returned a non-zero exit; **no** payload for a tool call refused before execution | stdin payload below; `hook_name: "PostToolUseFailure:Bash"` |
| `PermissionDenied` | no `PermissionDenied` payload observed on artifact `…+gb2309bcde.dirty.20261022` | two denial arms, both named below |
| `TaskCreated` | no `TaskCreated` payload observed on artifact `…+gb2309bcde.dirty.20261022` | trigger unavailable — see below |
| `TaskCompleted` | no `TaskCompleted` payload observed on artifact `…+gb2309bcde.dirty.20261022` | trigger unavailable — see below |

**Payload — `InstructionsLoaded`** (fired at session start because `<cwd>/CLAUDE.md` was loaded;
`<uuid>` and `<cwd>` stand in for the run's values):

```json
{"session_id":"<uuid>","transcript_path":"<cfg>/projects/<slug>/<uuid>.jsonl","cwd":"<cwd>",
 "hook_event_name":"InstructionsLoaded","file_path":"<cwd>/CLAUDE.md","memory_type":"Project",
 "load_reason":"session_start"}
```

**Payload — `PostToolUseFailure`** (the scripted turn ran `ls /tmp/h11/cwd/definitely-missing`,
which exited 2):

```json
{"session_id":"<uuid>","transcript_path":"<cfg>/projects/<slug>/<uuid>.jsonl","cwd":"<cwd>",
 "permission_mode":"default","hook_event_name":"PostToolUseFailure","tool_name":"Bash",
 "tool_input":{"command":"ls /tmp/h11/cwd/definitely-missing","description":"h11 failing tool probe"},
 "tool_use_id":"toolu_h11_ls","error":"Exit code 2","is_interrupt":false}
```

In the same run `PreToolUse` and `PostToolUse` were configured as controls: `PreToolUse` fired for
the failing call, `PostToolUse` did not — the failure arm replaces the success arm rather than
joining it.

**The two denial arms, named** (they bound what the `PermissionDenied` row means):

1. **Permission-system auto-deny.** Under `-p` with `--permission-mode default`, a `Read` of
   `/tmp/h11/missing.txt` (outside `cwd`) returned *"Claude requested permissions to read from
   /tmp/h11/missing.txt, but you haven't granted it yet."* No `PermissionDenied` payload was
   produced.
2. **Working-directory file-operation guard.** `rm -rf /tmp/h11/cwd/h11-nonexistent` returned
   *"rm in '/tmp/h11/cwd/h11-nonexistent' was blocked. For security, Claude Code may only remove
   files from the allowed working directories for this session: '/tmp/h11/cwd'."* This is a
   file-operation guard, not the permission system; no `PermissionDenied` payload was produced.

**What makes the `PermissionDenied` negative a measurement.** It rests on the discard model
measured in §2.3: an unaccepted key name drops the whole `hooks` block. `SessionStart` fired from
the same file that carried the `PermissionDenied` handler, so the block was accepted,
`PermissionDenied` was an accepted key, and the arm was live while both denial arms ran. The
absence of a payload is a non-firing on this artifact, not a configuration that never loaded.

**Why the task rows have no trigger.** The `-p` tool roster, read from the `system`/`init` line
(28 tools), contains `TodoWrite`, `Task`, `TaskOutput` and `TaskStop`, but no `TaskCreate` /
`TaskUpdate`; a scripted call returned
`<tool_use_error>Error: No such tool available: TaskCreate</tool_use_error>`. Recorded as: *no
`TaskCreated`/`TaskCompleted` payload observed; no `TaskCreate`/`TaskUpdate` in the `-p` roster,
trigger not issuable, surface untested in this mode.* The task tools are plausibly mode-gated and
only `-p` was reachable in this batch — the interactive/team roster was not measured — so this is
non-coverage of that mode, not a statement that the events do not fire.

### 2.3 Settings acceptance and matcher semantics (artifact-scoped)

Measured on the same artifact as §2.2, with `SessionStart` as the canary.

- **Accepted keys observed firing:** `SessionStart`, `UserPromptSubmit`, `PreToolUse`,
  `PostToolUse`, `PostToolUseFailure`, `Stop`, `SessionEnd`, `InstructionsLoaded`,
  `WorktreeCreate`.
- **Accepted keys, no payload.** Batch 1: `PermissionDenied`, `TaskCreated`, `TaskCompleted`.
  Batch 2: `Setup`, `StopFailure`, `ConfigChange`, `CwdChanged`, `FileChanged`,
  `WorktreeRemove`, `PostCompact`, `PermissionRequest`, `TeammateIdle`, `Elicitation`,
  `ElicitationResult`. Each key sat in a block whose `SessionStart` canary fired, so the block
  was accepted and the key is in the schema even where no payload followed.
- **A block with an unaccepted key name is discarded whole — measured, and the offender
  isolated (Batch 2).** A settings file whose `hooks` block held `SessionStart` plus a key the
  schema does not know (`H11NotAnEvent`; the entry shape was identical to accepted files)
  produced **no** `SessionStart` at all. The whole block is dropped, not the unknown entry
  alone. Reducing the Batch-1 negative pair the same way, `SessionStart` + `Setup` **fired**, so
  `Setup` is an accepted key and the Batch-1 offender was the kebab-case spelling
  `instructions-loaded`. The model is per-key-name rather than "that file was malformed": a file
  that parses and whose only defect is one unknown key loses its entire `hooks` block.
- **Matcher semantics.** Three `PreToolUse` containers on one event — absent `matcher`,
  `"matcher": "*"`, and `"matcher": "Bash"` — all fired for a single `Bash` call; `PostToolUse`
  fired for both an absent matcher and `"*"`. On this artifact an absent matcher means match-all.
- **Stream shape.** With `--include-hook-events`, each firing emits a `system` record with
  `subtype: "hook_started"` then `subtype: "hook_response"` (`hook_name` is
  `<Event>:<qualifier>`, e.g. `SessionStart:startup`, `PreToolUse:Bash`; the response carries
  `exit_code` and `outcome`).

### 2.4 Batch 2 (H-11) — reachability partition, artifact-scoped

Same artifact as §2.2, same launch recipe, scratch `HOME`/`CLAUDE_CONFIG_DIR`, fleet interlock
held for every launch. Load average 5.02 at the first launch and 5.66 at the last. Six launches;
cumulative census **17 of 17 dispositioned — 3 fired** (the ceiling rebased from the 11 counted
through Batch 1, recorded here unrounded). The partition sums to 17:

- **fired — 3:** `InstructionsLoaded`, `PostToolUseFailure`, `WorktreeCreate`
- **negative, trigger issued — 2:** `PermissionDenied` (both arms), `StopFailure` (`Stop` exit 1)
- **no trigger surface found — 2:** `Setup`, `WorktreeRemove`
- **trigger not issuable in `-p` — 2:** `TaskCreated`, `TaskCompleted`
- **non-coverage, surface named — 6:** `PermissionRequest`, `CwdChanged`, `TeammateIdle`,
  `PostCompact`, `Elicitation`, `ElicitationResult`
- **unmeasured at ceiling — 2:** `ConfigChange`, `FileChanged`

3+2+2+2+6+2 = 17. *Dispositioned* is not *measured*: six rows are declared non-coverage and two
were never exercised.

**Launch census, including the void row.** (1) unknown-key model probe; (2) `Setup` acceptance
probe; (3) twelve-key acceptance probe; (4) failing-`Stop` probe; (5) `--worktree` probe with a
logger that emitted no stdout — **void as a worktree run**: it aborted at worktree creation, so
it is not used as a row against `WorktreeRemove`; its one usable observation is that
`WorktreeCreate` fired before the abort; (6) `--worktree` probe with a control hook that emits a
path. Every run used the `SessionStart` canary from the same settings file.

| Event | Observation on artifact `…+gb2309bcde.dirty.20261022` | Evidence |
|---|---|---|
| `WorktreeCreate` | **fired** — reachable in `-p` via `-w/--worktree`; the handler's stdout is the created worktree path | payload below; `hook_started`/`hook_response` `WorktreeCreate` in the stream |
| `StopFailure` | negative **with the trigger issued**: a `Stop` hook that exited 1 (`outcome: error`) produced no `StopFailure` payload | the stream records `Stop` with `exit_code: 1`, `outcome: error`; no `StopFailure` hook record |
| `Setup` | key accepted; no payload in a plain `-p` session; no `-p` trigger surface found (`--help` exposes no init-only flag) | canary fired with `Setup` in the block |
| `WorktreeRemove` | no payload on session exit after a successful `WorktreeCreate`, and the worktree was left in place; `--help` exposes no removal path in `-p`, so firing on an **actual removal is untested** — a no-trigger-surface row like `Setup`, not a measured negative | `git worktree list` after the run; no hook record |

**Payload — `WorktreeCreate`** (from `-p "…" --worktree probe2`):

```json
{"session_id":"<uuid>","transcript_path":"<cfg>/projects/-tmp-h11-repo/<uuid>.jsonl",
 "cwd":"/tmp/h11/repo","hook_event_name":"WorktreeCreate","name":"probe2"}
```

There is no `permission_mode` field on this payload; `name` is the requested worktree name.

**`WorktreeCreate` is a control hook, not a notification.** A handler that only logged stdin
printed nothing, and the run aborted before the session started:
`Error creating worktree: WorktreeCreate hook failed: no successful output`. When the same
handler created the worktree itself and printed its path on stdout, the session started with
`cwd` set to that path (read from `system`/`init`). A `WorktreeCreate` handler is therefore
expected to produce the worktree path as its successful output, and the payload alone does not
let the run proceed.

**Non-coverage, declared — each with the missing surface named.**

- `PermissionRequest`, and `CwdChanged` insofar as it is the interactive `/cd` event:
  interactive-only. No `-p` surface exists for them and no pty harness was built in this batch.
- `TeammateIdle`: needs a team session; `-p` is not one.
- `PostCompact`: needs compaction to fire in `-p`; it was not provoked.
- `Elicitation` / `ElicitationResult`: the probe MCP server emits no `elicitation/create`, so
  only schema acceptance was measured, never firing.
- `ConfigChange`, `FileChanged`: reachable in principle in `-p` but not exercised — the launch
  budget closed at six. These are unmeasured, not negative.
- `TaskCreated` / `TaskCompleted`: see §2.2 — trigger not issuable in the `-p` roster.

---

## 3. Payload shapes (stdin JSON)

Every payload shares four fields: **`session_id`, `transcript_path`, `cwd`, `hook_event_name`**.
Event-specific additions:

| Event | Additional fields |
|---|---|
| `SessionStart` | `source` (e.g. `"startup"`) |
| `UserPromptSubmit` | `permission_mode`, `prompt` |
| `PreToolUse` | `permission_mode`, `tool_name`, `tool_input`, `tool_use_id` |
| `PostToolUse` | `permission_mode`, `tool_name`, `tool_input`, `tool_response`, `tool_use_id` |
| `Stop` | `permission_mode`, `stop_hook_active` (bool), `last_assistant_message` |
| `SessionEnd` | `reason` (e.g. `"other"`) |
| `WorktreeCreate` | `name` (requested worktree name); no `permission_mode` (§2.4) |
| `SubagentStart` | `agent_id`, `agent_type` (§3.1) |

**Observations (examples):**

```json
// SessionStart
{"session_id":"<uuid>","transcript_path":"<cfg>/projects/<slug>/<uuid>.jsonl",
 "cwd":"<cwd>","hook_event_name":"SessionStart","source":"startup"}

// PreToolUse
{"session_id":"<uuid>","transcript_path":"…","cwd":"<cwd>","permission_mode":"bypassPermissions",
 "hook_event_name":"PreToolUse","tool_name":"Bash",
 "tool_input":{"command":"echo hook6","description":"Echo hook6"},
 "tool_use_id":"chatcmpl-tool-…"}

// PostToolUse
{"…":"…","hook_event_name":"PostToolUse","tool_name":"Bash",
 "tool_input":{"command":"echo hook6","description":"Echo hook6"},
 "tool_response":{"stdout":"hook6","stderr":"","interrupted":false,"isImage":false,"noOutputExpected":false},
 "tool_use_id":"chatcmpl-tool-…"}
```

Fixture `hooks/hook-payloads.json` (authoritative).

**Cross-reference:** `tool_response` is the same structured outcome stored as `toolUseResult` in
the transcript (`session/session-store.md` §4.3) and surfaced by `PostToolUse`.

### 3.1 Subagent lifecycle payloads *(observed, #174)*

A run whose one turn issued a single **`Agent` tool call** (`subagent_type: "general-purpose"`)
fired `SubagentStart` on the spawn and `SubagentStop` when the child returned. The payloads:

```json
// SubagentStart
{"session_id":"<uuid>","transcript_path":"<cfg>/projects/<slug>/<uuid>.jsonl",
 "cwd":"<cwd>","agent_id":"a7540b846934e3f71","agent_type":"general-purpose",
 "hook_event_name":"SubagentStart"}

// SubagentStop
{"session_id":"<uuid>","transcript_path":"<cfg>/projects/<slug>/<uuid>.jsonl","cwd":"<cwd>",
 "permission_mode":"bypassPermissions","agent_id":"a7540b846934e3f71",
 "agent_type":"general-purpose","hook_event_name":"SubagentStop","stop_hook_active":false,
 "agent_transcript_path":"<cfg>/projects/<slug>/<uuid>/subagents/agent-a7540b846934e3f71.jsonl",
 "last_assistant_message":"SUBOK"}
```

- `SubagentStart` carries the **common four** + `agent_id` + `agent_type`, and **no
  `permission_mode`** (unlike `SubagentStop`, which does — because `SubagentStop` follows the same
  tool-permission envelope as `Stop`).
- `transcript_path` on both is the **parent** session's transcript; only `SubagentStop` adds the
  child's own file under `agent_transcript_path` (only known once the child has written one).

**Observation:** fixture `hooks/subagent-start.json` (the exact stdin bytes each hook received).

---

## 4. The stream surface — `--include-hook-events`

`--include-hook-events` (with `--output-format stream-json`) interleaves hook lifecycle records
into the output stream as objects with **`type: "system"`**:

| subtype | emitted | fields |
|---|---|---|
| `hook_started` | before a hook runs | `hook_id`, `hook_name`, `hook_event`, `uuid`, `session_id` |
| `hook_response` | after it exits | `hook_id`, `hook_name`, `hook_event`, `output`, `stdout`, `stderr`, `exit_code`, `outcome`, `uuid`, `session_id` |

`hook_name` is `"<Event>"`, or `"<Event>:<source>"` for `SessionStart` (e.g.
`"SessionStart:startup"`).

**Observation:** fixture `hooks/stream-hook-events.json` (exact `hook_started`/`hook_response`
objects for a `reply: done` turn, which fired `SessionStart`, `UserPromptSubmit`, `Stop`).

**Constraint (observed):** `--print` with `--output-format=stream-json` **requires `--verbose`** —
without it the CLI exits `1` with stderr
`Error: When using --print, --output-format=stream-json requires --verbose`.

---

## 5. Effect of a SessionStart hook (ties to the session store)

The observed CLI's own `SessionStart` hook is a **registration** step: the live-session registry entry
`<config-home>/sessions/<pid>.json` (observed in `session/session-store.md` §8) is produced by a
`SessionStart` (register) / `SessionEnd` (deregister) command-hook pair. So hooks are a real,
load-bearing part of the session lifecycle, not an add-on.

**Observation:** the observed CLI's live `settings.json` maps `SessionStart`→`register.sh` and
`SessionEnd`→`deregister.sh`; the corresponding `<pid>.json` registry entries exist for running
sessions. (Behavioral linkage, not a source read.)

---

## 6. Environment note — where hooks fired

In this environment the same hooks fired when passed as **`--settings <file>`** but **did not**
fire when passed as an inline `--settings '<json>'` string, nor when placed in a brand-new
config-home `settings.json` (with `hasCompletedOnboarding` and project trust both set).

**Not established:** the reason for that difference. Recorded so implementers do not over-fit —
the *payload shapes and event order* (§2–§4) are the stable observations; the *loading path* is not
pinned here.

---

## 7. Open questions / not reproduced

- **`Notification` / `PreCompact` payloads** — configured but not triggered; their field sets are
  unknown. (`SubagentStart` / `SubagentStop` are now observed — §3.1.)
- **`SubagentStart` firing on Jack's side (#174)** — the observed payload is pinned (§3.1), but
  Jack's `jack-hooks` bus does not yet **FIRE** the event on a real subagent spawn: the constant +
  payload landed (!264) with a payload test, but nothing asserts firing. That residual is owed by
  #174 (jack-core) and is tracked here as the **pending** conformance case
  `hooks/subagent-start.meta.json` (listed and counted by the runner, never dropped).
- **Matcher semantics** — whether a `matcher` key on the outer element restricts a hook to specific
  tools (e.g. only `Bash`), and the match grammar.
- **Hook output / control decisions** — whether a hook's **stdout** JSON can block, allow, or modify
  a tool call (the allow/deny/ask contract for hooks), and the exact JSON schema it would use.
- **Fail-open behaviour** — what happens when a hook exits non-zero or times out (plan §5 says
  "fail-open"; not observed here — all observed hooks exited `0` with empty output and the turn
  proceeded).
- **Hook types beyond `command`** (e.g. prompt/agent/http) — not exercised.
- **SessionStart `source` values** beyond `"startup"` (e.g. resume/clear/compact).
- **`--bare`** is documented (`cli-surface.md` §3) to "skip hooks"; the skip behaviour is not
  separately re-observed here.

---

## 8. Control contract — a PreToolUse hook can **block** a tool call *(observed, #66)*

A **`PreToolUse`** command hook may emit a decision JSON on **stdout** to block the call. Observed
with a hook `python3 hook.py` (configured under `hooks.PreToolUse`) that printed:

```json
{"decision":"block","reason":"blocked-by-hook66"}
```

For a `Bash` call (`echo hook66-test`):

- the tool **did not run** — the model's `tool_result` was `is_error: true`, **content = the
  `reason` string** (`"blocked-by-hook66"`);
- the model reported: *"The command was **blocked** … a `PreToolUse:Bash` hook intercepted the call
  and returned the error `blocked-by-hook66`"*.

So the **deny schema is `{"decision":"block","reason":"<text>"}`**, and the `reason` becomes the
tool_result content the model sees.

`PreToolUse` is not the only control hook in this set: **`WorktreeCreate` is also a control hook**
(§2.4) — its stdout must be the created worktree path, and empty stdout aborts the launch
(`WorktreeCreate hook failed: no successful output`).

**PreToolUse stdin payload (observed, confirms §3):**
```json
{"session_id":"…","transcript_path":"…","cwd":"…","permission_mode":"bypassPermissions",
 "hook_event_name":"PreToolUse","tool_name":"Bash",
 "tool_input":{"command":"echo hook66-test","description":"Echo test string"},
 "tool_use_id":"chatcmpl-tool-…"}
```

**Observation:** fixture `hooks/hook-control.json`.

### 8.1 Allow, fail-open, and the matcher *(observed, #66 follow-ups)*

| Behavior | Hook | Observed outcome |
|---|---|---|
| **Allow** | prints `{"decision":"approve"}` | the tool **runs** (no block) — `approve` is the non-block decision |
| **Fail-open** | exits **non-zero** (`exit 1`) | the tool **ran** — a failing hook does **not** block; the turn proceeds (matches plan §5) |
| **Matcher** | `{"matcher":"Read","hooks":[…]}` on `PreToolUse`, then a `Bash` call | the hook **did not fire** for Bash (its log stayed empty) ⇒ `matcher` **restricts** the hook to the matching tool |

**Consequence for Jack:** `{"decision":"approve"}` = allow; the command runner is **fail-open**
(non-zero ⇒ proceed); and `matcher` is a **tool-name filter** on the outer hook element.

### 8.2 PostToolUse add-context *(observed, #66)*

A **`PostToolUse`** hook can deliver context to the model via the **`hookSpecificOutput`** form:

```json
{"hookSpecificOutput":{"hookEventName":"PostToolUse","additionalContext":"CTX66-B"}}
```

**Observations:**
- With that output, the model **received `CTX66-B` as a hook-context message** ("there's a hook
  message `CTX66-B`") — the context is delivered to the model, **not appended to the tool_result**
  (the `tool_result` stayed `"post66"`).
- A **bare top-level** `{"additionalContext":"CTX66-A"}` delivered **nothing** (the token never
  appeared in the transcript). So the **nested `hookSpecificOutput.additionalContext`** is the form.

**Consequence for Jack:** PostToolUse context uses `hookSpecificOutput.additionalContext` and is
surfaced to the model as a **separate hook-context message**, leaving the tool result unchanged.

**Not reproduced:** the **`ask`/modify** decision string, the `matcher` **grammar beyond an exact
tool name** (wildcards/regex), and fail-open on a **timeout** (only non-zero exit was probed).

### 8.3 Enforcement in Jack *(in-tree implementation, #388)*

This section is **not** an observation of the reference; it records how Jack applies the §8
contract, so a reader can see the gaps.

- **A `PreToolUse` deny gates the call.** Jack runs the event's hooks **synchronously** at the
  dispatch seam, before the tool executes. A `Blocked` outcome — the §8 `{"decision":"block"}`
  form, or the nested `hookSpecificOutput.permissionDecision:"deny"` form that the dev plugin's
  `main-protect` guard prints — is returned to the model as an `is_error` `tool_result` whose
  content is the reason, and **the tool does not run**. `PostToolUse` does not fire for a refused
  call (the §2.2 "refused before execution" arm). Measured on Jack `main` `b161f7d9`: the hook
  printed the deny and the call ran anyway — the outcome was parsed and discarded.
- **Plugin hooks are bound to their root.** A `--plugin-dir` root's `hooks/hooks.json` commands are
  rewritten so `${CLAUDE_PLUGIN_ROOT}` / `$CLAUDE_PLUGIN_ROOT` (and the `JACK_PLUGIN_ROOT`
  spellings) expand to the root, and both names are exported to the hook process. Measured on
  `main` `b161f7d9`: both variables were unset, so `${…}/hooks/x.sh` resolved to a missing file and
  the guard did nothing, silently.
- **A hook that cannot run is reported.** A spawn error, a non-zero exit or a timeout contributes a
  plain-language notice on the session (the TUI notice row, or the debug stream under `-p`); the
  gate stays fail-open for that hook (the §8.1 measured arm).
- **Declared limits.** The gate covers the **lead** agent's tool calls; a sub-agent's calls still
  run under the child's own observer, which does not yet carry the seam. `matcher` alternation
  (`"Read|Grep|…"`) is a Jack extension required by the shipped plugin configs — the reference's
  grammar beyond an exact tool name is unmeasured.
