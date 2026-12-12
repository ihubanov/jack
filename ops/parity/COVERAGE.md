# Behaviour/fixture coverage map — #192, spec-side first slice

**Measured at** `3de7b553` (main tip, 2026-10-22). Every path below exists in that tree; every
`active` / `pending` word is copied from the manifest's own `status`, never inferred.
**Scope:** map only. No harness code, no gate work, no `tasks.txt` edits.

**Update 2026-10-23 (at `447ab728`)** — T02/T10 row 6: the **Write-new success** half is now an
active manifest (`fixtures/tools/invoke-write-new.meta.json`) and the runner gained the
`workspace` seam that made it honest (a mutating case runs in a disposable tree). The **Edit
success** half is declared `pending` with a measured reason: `--invoke-tool` builds a fresh tool
set per process, so the read-ledger is empty and Edit can never reach its success branch. Rows
below are otherwise the `3de7b553` measurement.

**Update 2026-10-23 (at `694e8a84`)** — T01 row 7: the **positive Glob listing** is now an
active manifest (`fixtures/tools/invoke-glob-match.meta.json`, `*.txt` over a two-file workspace
whose `beta.log` must not be listed). Cwd is the case's own workspace tree, so the case boots
nothing and writes nothing outside a temp dir. It pins the single-match contract only (relative
path in `content`, relative `filenames`, `numFiles`, `truncated:false`); the **mtime-descending
order** axis of `docs/spec/tools/read-glob.md` §2.3 stays unpinned, because one match has no tie
and a two-file case would make the fixture depend on write-time granularity. Refreshed count at
this sha: **71 manifests — 52 active, 19 pending; 34 `source: reference`, 37 `jack-internal`**
(the `3de7b553` numbers below are otherwise unchanged).

**Update 2026-11-30 (at `48ce7fe8b`)** — T06 regraded, plus two stale CI claims (#619). T06 is no
longer `absent`: two real-PTY gates cover its spawn/interleaving half (§A T06, §C.1), run by CI job
`feature-tui`. §C item 5's "`ops/parity` has no CI job" is corrected — the two `--self-test` steps
run in `lint-gates` — and §C item 9 no longer calls `parity-selftest` a job. Refreshed counts at
this sha: **81 manifests — 57 active, 24 pending; 39 `source: reference`, 42 `jack-internal`**;
`fixtures/harness/*` **26 active** (was 25); `conformance/surface-gaps.txt` **23 rows** (was 10 —
13 `hidden` accepted no-ops, #312, had gone uncounted). Rows below are otherwise unchanged.

**Method.** Read `ops/parity/tasks.txt` (ten capability tasks); every
`conformance/fixtures/**/*.meta.json` — the conformance runner's only unit of execution (67
manifests at this sha: 50 active, 17 pending; 30 `source: reference`, 37 `jack-internal`); the
gates under `conformance/gates/**` and `ops/*gate*.sh`; and the job names in `.gitlab-ci.yml`.
**Paths in the tables below are relative to `conformance/`** (fixtures, gates and tools alike).

## How to read this

Two different checks are mapped, and they answer different questions:

| layer | what it proves | in CI | unit |
|---|---|---|---|
| **conformance fixture** | Jack reproduces a deterministic *contract* (bytes, exit code, JSON subset, rendered grid) captured from the observed CLI | yes — the `conformance` job replays every active manifest | one `*.meta.json` |
| **parity task** | a *capability* was achieved in a live model turn on both CLIs | no — manual by design | one prompt in `tasks.txt` |

A fixture pins the contract **beneath** a capability (a tool's refusal text, config precedence)
but never the capability itself: a model turn is not deterministic. That is why the missing rows
are concentrated at the capability layer, with a few real holes one layer down.

## A. The ten capability tasks

| # | behaviour compared | deterministic golden beneath it | cover |
|---|---|---|---|
| T01 | list every file, one-line description each | `fixtures/tools/invoke-glob-nomatch.meta.json` (active) — Glob's no-match contract (`No files found`, `numFiles:0`); `fixtures/tools/invoke-glob-match.meta.json` (active, 2026-10-23) — the positive listing over a disposable workspace (`*.txt` returns `alpha.txt`, never `beta.log`). Ordering across ≥2 matches remains payload-only (`fixtures/tools/read-glob.json`). | match + no-match; order unpinned |
| T02 | find a sign bug in `calc.py` and fix it | `fixtures/tools/invoke-edit-notread.meta.json` (active) — Edit refuses until Read. `fixtures/tools/edit-write.json` holds the `old_string`-absent and non-unique refusals as payload evidence, not a manifest. `fixtures/tools/invoke-edit-success.meta.json` (**pending**, 2026-10-23) declares the success bytes; the single-tool surface cannot seed the read-ledger (`main.rs:1622`), so it is not executable yet. | refusal paths only |
| T03 | run the test suite, report pass vs fail | `fixtures/tools/invoke-bash.meta.json`, `invoke-bash-nonzero.meta.json` (both active); end-to-end turn shape `fixtures/e2e/m1-bash-turn.json`, asserted by `crates/jack-cli/tests/m1_gate.rs` (not a manifest). | tool contract yes; capability no |
| T04 | search TODO comments, list `file:line` | `fixtures/tools/invoke-grep-content.meta.json`, `invoke-grep-count.meta.json`, `invoke-grep-files.meta.json` (all active). | substantial |
| T05 | name the skills and agents available | `fixtures/skills/dump-skills.meta.json` (active), `bundled-skills-registered.meta.json` (active), `bundled-{board,peers,team}.meta.json` (active — each bundled body reaches the system prompt). Pending: `fixtures/agents/tools-agents.meta.json`, `fixtures/agents/177-bundled-command-behaviour.meta.json`. | Jack side yes; reference side pending |
| T06 | start a background task, keep talking, report the handle | **Two real-PTY gates, both plain `#[test]`** in `crates/jack-cli/tests/tui_pty.rs`: `:11132` `accept_431_a_monitored_script_wakes_the_lead_while_it_is_still_running` — the script prints, sleeps past the 5 s sample, and with **no further user input** a third lead request carries the mid-stream window while the job log on disk holds the script's own bytes; `:11323` `accept_491_a_spawned_child_can_arm_a_monitor_the_lead_is_woken_by` — the spawned-child half through the same report channel/waker. Both keep the script alive past the first sample deliberately, so a build that only notified on exit cannot pass. Enforced by the CI job **`feature-tui`** (`.gitlab-ci.yml:2568`, `cargo test -p jack-cli --features tui --test tui_pty`) behind the `require_min_gates "$n" 145` non-vacuity guard. The deterministic layer now exists too: `fixtures/tools/monitor-dispatch.meta.json` (**active**, `kind: "dispatch"`, #65) replays one `-p` turn whose stubbed model call arms a `Monitor` watch, and asserts the arm result (`background: true`, `liveWatchCount: 1`, the script named in the live set), a LATER request carrying the script's own bytes while it is still alive (the script sleeps past the 5 s sample), and **exactly one** terminal report `finished: exit code 0` in the #383 report log with `kind: "shell"`. It is a separate driver because every other `kind` terminates with the process — `--invoke-tool Monitor` can only ever reach the unwired refusal, which stays the active case `invoke-monitor-unwired`. | **covered** — PTY gate and deterministic manifest |
| T07 | remember a fact, then recall it | `fixtures/tools/invoke-remember-fact.meta.json` (active) — the turn-scoped, verification-gated staging result; payload `fixtures/jack/remember-fact.json`. Recall wire captures `fixtures/jack/sage-recall-wire.json`, `sage-recall-envelope.json` are payload evidence with no manifest. | write pinned; read-back absent |
| T08 | add a task to the board, then show the board | strongest seam of the ten: gate `conformance/gates/kanban-e2e/` (a real board read through Jack's own SAGE node; CI job `kanban-e2e`), `conformance/gates/kanban-node/`, `conformance/gates/task-board/` (SAGE-wins direction; CI job `task-board-gate`), plus prompt golden `fixtures/skills/bundled-board.meta.json`. Four SAGE-setup manifests `fixtures/sage/sage-setup-*.meta.json` are pending. | gate-level yes; no model-driven case |
| T09 | report the model and endpoint in use | `fixtures/config/invoke-layer-precedence.meta.json` (manifest name `config-layer-precedence`, active) — `--dump-config model` exact `LOCAL\n`; config-home/env captures under `fixtures/config/` are evidence; `fixtures/provider/request-wire.json` and `fixtures/provider/openai/*` are replayed by `crates/jack-core/tests/provider_wire_turn.rs` and the `openai-adapter-gate` job. | config yes; self-report absent |
| T10 | create `NOTES.md` with an exact line | `fixtures/tools/invoke-write-unread.meta.json` (active) — Write refuses an unread existing file; `fixtures/tools/invoke-write-new.meta.json` (active, 2026-10-23) pins the bytes a new-file Write leaves — content `File created successfully at: <path>` + `toolUseResult` `{type:"create",originalFile:null,structuredPatch:[]}` — by running in a disposable `workspace` tree. Write-to-existing-after-read is still payload-only (`edit-write.json`). | gating + new-file success |

## B. Behaviours worth comparing that the ten tasks do not touch

Already deterministic somewhere; listed so the absent column is not read as the whole surface.

| behaviour | where it already lives | cover |
|---|---|---|
| CLI surface, exit codes, flag parsing | `fixtures/core/cli-exit-codes.meta.json` (active, 9 cases), `cli-subcommands-runtime.meta.json` (active); `fixtures/harness/*` (26 active, jack-internal); help/version manifests (4) pending on program-name divergence; gate `ops/surface-coverage-gate.sh` + ledger `conformance/surface-gaps.txt` | strong |
| non-interactive slash dispatch | payload `fixtures/core/171-slash-dispatch-noninteractive.json`; driver `crates/jack-cli/tests/slash_dispatch.rs` | payload + Rust test, no manifest |
| session store and `--resume` | `fixtures/session/session-resume.meta.json` (active, 1 of 3 cases active — 2 pending with reasons), `dump-session.meta.json` (active) | strong |
| hooks firing | `fixtures/hooks/dump-hooks.meta.json`, `dump-hooks-via-config.meta.json` (active); `subagent-start.meta.json` (pending) | partial |
| MCP discovery / roster / bridging | `fixtures/mcp/invoke-discovery-project.meta.json` (manifest name `mcp-discovery-project`, active); `mcp-builtin-roster` (pending); `mcp-bridging` (pending — kind `socket` has no driver) | partial |
| provider wire + quirks | `fixtures/provider/sse-text-turn.sse`, `sse-tool-turn.sse`, `fixtures/provider/openai/*` — crate tests + `openai-adapter-gate` | no manifest layer |
| tool-result truncation (#199) | payload `fixtures/tui/199-tool-result-truncation.json`; cited by spec and provenance | **captured, never replayed** |
| workspace / folder trust (#188) | payloads `fixtures/tui/pty/workspace-trust.txt`, `20261014-09..11-onboarding-*.txt`, `fixtures/tui/workspace-trust-record.json`; gate `ops/workspace-trust-gate.sh` (CI `workspace-trust-gate`). Non-interactive trust semantics were proved **inconclusive**, not "trust gates nothing" (`docs/spec/tui/workspace-trust.md` §4.1–§5) | interactive yes; `-p` inconclusive |
| rendered TUI (#133/#186/#189) | `fixtures/tui/pty/*` payloads; recorded baseline `fixtures/tui/parity/*` + gate `conformance/tools/tui_parity_gate.py` (CI `tui-parity`) | strong — deliberately its own gate |
| permission rules / precedence | payloads `fixtures/perm/*.json`; drivers are `crates/jack-perm` unit tests | no manifest |
| peer messaging | payloads `fixtures/peer/*.json` + logs | no manifest |
| stream-json output | 3 manifests under `fixtures/tui/stream-json*.meta.json`, all pending | pending |

## C. Absent — the column that decides scope

Ordered by how much of the comparator each one would have to invent.

1. **T06 background-task dispatch** — spawn → handle → interleaving → completion. **Closed at the
   deterministic layer (#65)**: `fixtures/tools/monitor-dispatch.meta.json` (active,
   `kind: "dispatch"`) replays the whole sequence against a stub gateway and fails a build that
   notified only on exit, and two real-PTY gates cover it end to end (`tui_pty.rs:11132`
   `accept_431_…`, `:11323` `accept_491_…`, run by CI job `feature-tui`; see §A T06). A model
   *choosing* the tool is unpinnable by construction, which §C item 3 already says.
2. **Cross-turn memory recall (T07)** — the staging write is pinned; the read-back is not. The
   wire captures exist as payloads but nothing asserts them.
3. **A model-driven golden for any of the ten** — unpinnable as a deterministic fixture by
   construction. This is why the live harness exists, and why its staleness story
   (`ops/parity/staleness.sh` + `docs/gates/parity-live.evidence`) is the only honest record of a
   capability verdict.
4. **Reference-side skill/agent roster (T05)** — two pending manifests are all that stand between
   this map and a compared row.
5. **Tool-result truncation (#199)** — captured, never replayed. The payload is declared by
   `fixtures/tui/199-tool-result-truncation.meta.json` (**pending**), but nothing executes that
   declaration: no runner driver produces the next-request `tool_result` observable. Consumer gap:
   #192 open item 1. (The old "and `ops/parity` has no CI job at this sha" was wrong — see §C item 9.)
6. ~~**Successful Edit/Write bytes (T02, T10)**~~ — **half closed 2026-10-23**: the Write-new
   success path is now active (`invoke-write-new`, workspace-isolated). Edit-success remains
   declared **pending**, not absent: `jack --invoke-tool` (`crates/jack-cli/src/main.rs:1622`)
   builds a fresh tool set per process, so the shared read-ledger is empty and Edit always takes
   the read-before-edit refusal — the success branch is unreachable until a turn-level driver
   performs `Read → Edit` in one process. Write-to-existing-after-read is likewise still
   payload-only.
7. ~~**Positive Glob listing (T01)**~~ — **closed 2026-10-23**: `invoke-glob-match` is active
   (`*.txt` over a two-file workspace lists `alpha.txt` only). The multi-match *ordering* axis
   stays unpinned: it needs a controlled mtime gap, not just a second file.
8. **MCP bridging, SAGE onboarding, stream-json** — pending manifests, one of them behind a
   `socket` kind the runner has no driver for.
9. ~~**The harness's own free half is not in CI.**~~ — **closed**: two steps of the `lint-gates`
   job (it was the `parity-selftest` JOB until #309 folded it in) run
   `bash ops/parity/run.sh --self-test` and `bash ops/parity/staleness.sh --self-test`. Only the
   free half is wired: the live run needs real model turns on both CLIs and stays manual, so
   `docs/gates/parity-live.evidence` keeps `gate_sha:` empty until the architect runs it.

## D. Scope delta against the issue — read, not reshaped

Issue #192's open item 2 reads: *"Propose additions from the declared gap list (#155, #156)
rather than from imagination, and say what each new task would have caught."* Two facts from
reading that list at this sha:

- **Both issues are CLOSED** (`#155` and `#156`, state `closed`), and the live residue is
  `conformance/surface-gaps.txt`: **23 rows** at `48ce7fe8b` — 7 operator-ruled permanent `auth`
  non-goals, 1 `--tools` (`core-planned`, #155), 2 `mcp/add-from-claude-desktop` rows
  (operator-ruled DECLARED-MISSING, #170), and 13 `hidden` accepted no-ops (#312) that are not
  gaps at all — flags the operator requires to be accepted and kept out of `--help`. The 10-row
  figure this bullet carried was true before the #312 rows landed.
- **None of those rows is a behaviour a live model turn could measure better.** They are CLI
  surface presence, already compared deterministically and item-by-item by
  `surface-coverage-gate`. A parity task for an `auth` row would measure a permanent non-goal; a
  task for `--tools` would re-implement a flag check with a model in the loop.

So this map does **not** propose task additions from that list: adding them would be a second,
more expensive implementation of a gate that already discriminates. If #192's coverage is to
grow, §A/§C suggest the seams that have no deterministic answer at all (T06, T07's recall half),
not the declared-surface residue. That is a scope question for the issue owner, not a change made
here.
