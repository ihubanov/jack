# Spec: Bundled commands — the four clean-room rebuilds (#177)

**Area:** `area::agents` (with `area::skills`, `area::core`) · **Issue:** #177 · **Status:** M-observation
**Reference under test:** `claude-local` @ `77c0428` (the held pin; see `docs/provenance.md`)
**Oracle:** the reference's own `--print --output-format stream-json` `init` event, whose `slash_commands`
and `skills` arrays are the reference listing what it exposes. Fixtures:
`conformance/fixtures/tui/stream-json.jsonl`, `…-session-hooks.jsonl`.

> Clean-room reference material. Every claim cites an **observation** of the running binary; no
> reference source was read. The clean-room guard
> (`.claude-local/plugins/jack-marketplace/plugins/jack-dev/hooks/clean-room-guard.sh`) denies reads
> under the reference tree; execution is permitted and is the only evidence used here.

---

## 1. What is authorised, and by whom

**Authority: the operator ruling of 2026-10-13** on `docs/claude-local-inventory.md` (decisions recorded
in `docs/operator-decisions.md`, §"The claude-local inventory, ruled"; the file itself is RULED at
`docs/claude-local-inventory.md` §5). On the question *"any vendor-derived command worth a clean-room
rebuild"* the operator answered **YES**, and the supervisor took the approval as the four proposed:

> **`remember`, `verify`, `orchestrate`, `loop`** — each **gated on its own provenance row citing an
> execution of the reference, never its source**. The other 14 vendor-derived commands are **not**
> approved by this ruling.

Two facts follow and are load-bearing:

1. **The four are the whole scope.** `docs/claude-local-inventory.md` §2 counts **18** vendor-derived
   bundled commands (`batch`, `claude-api` +content, `claude-in-chrome`, `debug`, `keybindings-help`,
   `loop`, `lorem-ipsum`, `orchestrate`, `remember`, `schedule`, `simplify`, `skillify`, `stuck`,
   `update-config`, `verify` +content, `index.ts`). This page covers **four**. Do not widen it: a fifth
   command is a new operator question, not a spec edit.
2. **The gate is an execution, not the file.** A clean-room rebuild is permitted only once a provenance
   row exists that cites an **execution** of the reference (the command's observed behaviour), never its
   source. §3 states exactly what that row must contain.

## 2. What the reference actually exposes (observed)

The `system`/`init` event the reference emits in headless mode carries its own **`slash_commands`** and
**`skills`** arrays — the reference naming the commands and skills it has loaded. In **two independent
captures** at the held pin (`1.0.0-local+g77c04285d.20261004`) the arrays are:

| array | `orchestrate` | `remember` | `verify` | `loop` |
|---|---|---|---|---|
| `slash_commands` (24 / 50 entries) | **present** | absent | absent | absent |
| `skills` (13 / 31 entries) | **present** | absent | absent | absent |

So of the four authorised targets, the reference exposes **`orchestrate` only**; `remember`, `verify` and
`loop` appear in **neither** array — despite `docs/claude-local-inventory.md` §2 listing all four as
vendor-derived command *files* in the source tree.

**Recorded, not reconciled** (house style for a real discrepancy — see `conformance/fixtures/tui/pty/README.md`):
the **file-based** inventory and the **runtime-exposed** surface disagree for **3 of the 4** approved
targets. Plausible causes not yet distinguished: the commands are disabled by config, are not registered
as slash-commands in this environment, or the inventory's file list is broader than what the running
binary loads. **Non-coverage:** both captures ran with `--bare`; the arrays are reported exactly as
captured, without asserting they are exhaustive for every environment.

**Observation:** fixtures `tui/stream-json.jsonl` and `tui/stream-json-session-hooks.jsonl` (`init` event).

### 2.1 Why this matters before any rebuild

A clean-room rebuild is of a **behaviour**. If three of the four commands are not reachable in the
reference as captured, then *what is being rebuilt* is an open question for those three, not an
implementation detail. Settling §2's discrepancy is therefore the **first** task of #177, ahead of
writing any command text.

## 3. The clean-room gate (what a provenance row must cite)

A rebuild of any of the four may proceed only with a provenance row that meets this bar:

- **Established by an EXECUTION of the reference** — the command invoked against the running binary, the
  observed result recorded. **Never the source**: no read of the reference tree (the guard denies it), no
  paraphrase of a vendor file.
- **Observation-only wording** — the row states what was *seen*, with the fixture that carries it, in the
  format of the other rows in `docs/provenance/agents/` (Behaviour · Established by · Spec page · Fixture).
- **A fixture that carries it** — a capture under `conformance/fixtures/` (a `stream-json`/`--debug`
  transcript, a pty grid, or a `capture_gateway.py` request body — see §5) so the claim is re-checkable.
- **Non-coverage declared** — what was *not* observed (config-dependent exposure, uninvoked branches) is
  named, not left implicit.

A row that cites a source file, or asserts a behaviour no execution produced, fails the gate — this is the
same discipline #176 used to re-author `peers`/`team` from Jack's own surfaces
(`docs/provenance/agents.md`, 2026-10-13).

## 4. Status per command

| command | exposed by the reference (§2) | behaviour observed | in Jack today |
|---|---|---|---|
| `orchestrate` | **yes** — `slash_commands` **and** `skills` | **no** — behaviour capture pending (§5) | ABSENT |
| `remember` | **no** — neither array at the pin | no | ABSENT |
| `verify` | **no** — neither array at the pin | no | ABSENT |
| `loop` | **no** — neither array at the pin | no | ABSENT |

`orchestrate` is the one target whose reachability is confirmed; the other three are **unreached**, not
"missing" — an unreached state is recorded as such (see `conformance/fixtures/tui/pty/README.md`, which
keeps `INCONCLUSIVE` distinct from `MISSING`).

## 5. How the remaining observations are made

**To observe a command's behaviour** (the gate's requirement, §3):

1. **Reachability first.** For `remember`/`verify`/`loop`, re-run the headless capture **without** `--bare`
   and from a controlled `CLAUDE_CONFIG_DIR`, to settle whether §2's absence is a config/registration
   effect or genuine. Record the resulting `slash_commands`/`skills` arrays as the fixture.
2. **Behaviour.** Invoke the command and capture what it does. A file-based command typically injects an
   instruction into the turn, so the observable is the **request body** the reference sends — captured
   with `conformance/tools/capture_gateway.py` (the same oracle used for the system prompt, §"System
   prompt / identity block"), which records the `system`/messages block. For a TUI-only surface, drive it
   with `conformance/tools/capture_tui.py` (pyte grids).

**Launch protocol (fleet rules; `conformance/fixtures/tui/pty/README.md`, §"2026-10-14 first-run").** A
reference launch must be run under the fleet interlock and **network-isolated**, because a bare launch was
observed to `git clone …/hunch.git` and pip-install into `$HOME` at session start:

```
/tmp/jack-fleet/probe-run unshare -rn <cmd …>      # one observed-binary launch at a time, fleet-wide
```

Use a scratch environment where onboarding must not interfere, and `CLAUDE_LOCAL_NO_AUTO_UPDATE=1` so the
launcher uses the prebuilt `dist/cli.mjs` rather than rebuilding. Route every observed-binary launch
through `/tmp/jack-fleet/probe-run` (a launch outside it is a fleet-policy violation, not just a style
one).

**Interlock + budget:** one reference execution at a time, fleet-wide. The four behaviour captures are
serialised; `orchestrate` (§4) is the unblocked one to take first.
