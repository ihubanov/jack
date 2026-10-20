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

**Recorded, and now reconciled (§2.1):** the **file-based** inventory and the **runtime-exposed** surface
disagree for **3 of the 4** approved targets. A **third** environment — a fresh scratch
`CLAUDE_CONFIG_DIR`, no plugins, no MCP — reproduces the same arrays (`slash_commands` 24, `skills` 13,
`orchestrate` present, the other three absent), and **invoking** the three returns `Unknown skill: <name>`
with no model turn (§2.1). So the three are genuinely unreachable here; the file-based inventory lists
command *files* the running binary does not load. **Non-coverage:** the underlying why (disabled by config
vs. absent from the build) is not distinguished; the arrays are reported exactly as captured, without
asserting they are exhaustive for every environment.

**Observation:** fixtures `tui/stream-json.jsonl` and `tui/stream-json-session-hooks.jsonl` (`init` event).

### 2.1 Settled (2026-10-20): the three are genuinely unreachable

A clean-room rebuild is of a **behaviour**. Invoking each of `remember`, `verify` and `loop` as a slash
command in the reference (**a fresh scratch `CLAUDE_CONFIG_DIR`**, netns-isolated through the fleet
interlock) ends the turn with `result: "Unknown skill: <name>"`, `num_turns: 2`, `duration_api_ms: 0`,
and **no model request recorded** by the capture gateway — the command resolves to no skill and does
nothing. So §2's absence is genuine, not a listing effect: for these three, *what is being rebuilt* has
**no reference behaviour to match** (§4). `orchestrate`, which IS reachable, is the one target whose
behaviour can be captured — and is (§5). This was §2.1's "first task"; it is done.

**Observation:** `conformance/fixtures/agents/177-bundled-command-behaviour.txt` §A.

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
| `orchestrate` | **yes** — `slash_commands` **and** `skills` | **yes** — usage template (no args); `# Orchestrated Analysis:` block (with args) (§5) | ABSENT |
| `remember` | **no** — neither array, and **`Unknown skill` when invoked** (§2.1) | no — unreached | ABSENT |
| `verify` | **no** — neither array, and **`Unknown skill` when invoked** (§2.1) | no — unreached | ABSENT |
| `loop` | **no** — neither array, and **`Unknown skill` when invoked** (§2.1) | no — unreached | ABSENT |

`orchestrate` is the one target whose reachability and behaviour are both confirmed. The other three are
**unreached** — not "missing", and not merely unlisted: invoking each returns `Unknown skill: <name>`
with no model turn (§2.1), so the observed state is recorded as such (see
`conformance/fixtures/tui/pty/README.md`, which keeps `INCONCLUSIVE` distinct from `MISSING`). A rebuild
of `remember`/`verify`/`loop` therefore has **no reference behaviour to match**; it would be a new
feature, not a clean-room parity rebuild — an operator question, not a spec edit.

## 5. How the observations were made (and what remains)

Behaviour is observed with the **capture gateway** (`conformance/tools/capture_gateway.py`): the
reference is pointed at it via `ANTHROPIC_BASE_URL`, one `-p` turn is run, and the **request body it
sends** is recorded — for a command, the expansion is what it injects into the turn.

1. **Reachability (done — §2.1).** `-p "/<name> PROBE_MARKER"` for each of the four, in a fresh scratch
   `CLAUDE_CONFIG_DIR`. `orchestrate` expands; `remember`/`verify`/`loop` return `Unknown skill: <name>`
   with no model request. Fixture `agents/177-bundled-command-behaviour.txt` §A.
2. **Behaviour — `orchestrate` (done).** `-p "/orchestrate"` (no args) injects the usage template;
   `-p "/orchestrate <args>"` injects the `# Orchestrated Analysis: <args>` block. Both differ from a
   plain `-p "hello"` control, which carries no `<command-message>`. Fixture §B / §C.
3. **Remaining (not capturable as the reference stands).** The synthesis *content* `orchestrate` produces
   (the §C `Synthesis failed` line is an **instrument** artifact — the gateway answers with an SSE
   stream the synthesis sub-call cannot JSON-parse), and any behaviour of the three unreachable names.

**Non-coverage:** §B/§C observe the **instruction** the command places in the turn, not what the model
does with it — the gateway returns a canned turn, so no model output is observed.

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
