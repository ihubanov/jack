# M7 gate — crown-jewels parity (#90)

**Owner:** jack-tools (author). **Runner:** jack-architect (two-party rule: owner ≠ runner).
**One command:** `conformance/gates/m7-crown-jewels/run.sh`

This gate is **stub-proof**: it drives the *built binary* against the live systems and asserts on
the observed output. It does **not** read `jack` source, so a stub that doesn't really wire the
crown jewels cannot pass. Each check exits `PASS` / `FAIL` / `BLOCKED` (a missing dependency is
`BLOCKED`, never a silent pass).

## What it checks (the M7 acceptance)

| # | Property | Asserted against |
|---|---|---|
| 1 | **Egress guard blocks `anthropic.com`** at the send site | the byte-exact refusal from `docs/spec/tools/webfetch.md` §2 |
| 2 | **SAGE recall/record works against a LIVE SAGE node** | `docs/spec/beast/beast-sage-bridges.md` §2 (`remember_fact` staging shape) + a live-node recall round-trip |
| 3 | **Vision bridge strips images for a text-only model** | `beast-sage-bridges.md` §4 (bridge-off default; strip when enabled) |
| 4 | **The interaction:** (2) still works **while `anthropic.com` is blocked** (§1 active) | #1 and #2 in the same session — the M7 acceptance's egress-guard half |

Check **4** is the point of the gate: a recall/record run must not depend on reaching
`anthropic.com`. The egress guard and the SAGE client must coexist.

## The precondition — INVALID, never "agreement on absence"

A check whose **live side returns nothing** is **`INVALID`**, not a pass. This is deliberate: the
M5 gate once scored *23 rows PARITY on a zero-byte capture*, because every row was "absent in both"
— agreement measured against nothing. So here:

- An **empty jack transcript** (no `assistant`/`result` frame) invalidates the check.
- An **unreachable SAGE node** (`SAGE_HEALTH`, default `http://127.0.0.1:8099/health`) invalidates
  checks 2 and 4 — you cannot judge a recall/record round-trip with no SAGE.
- Check 2 records a **unique probe token**, then requires a **later run to recall it**. If the recall
  returns no record for the probe, the check is **`INVALID`**, not a pass.

Exit code is `0` **only** if every check is `PASS` (and at least one passed). `FAIL`, `BLOCKED`, or
`INVALID` are all non-zero — an unjudgeable run can never be a pass.

## How to run

```sh
# from the repo root, on a machine with the local gateway AND a live SAGE node
JACK_BIN=target/debug/jack ANTHROPIC_BASE_URL=<local gateway> \
SAGE_HEALTH=http://127.0.0.1:8099/health \
  conformance/gates/m7-crown-jewels/run.sh
```

## Self-test — positive AND negative samples (run by CI)

A precondition nobody has watched fire is not evidence (that's how the M5 gate shipped vacuous
PARITY rows on a zero-byte capture). Mirroring `ops/m6-peer-gate.sh`, the gate ships a
`--self-test` that CI **executes** (job `m7-crown-jewels-selftest`), exercising the assertion
engine against **positive and negative** samples with no gateway, no SAGE, and no jack:

```sh
bash conformance/gates/m7-crown-jewels/run.sh --self-test
```

```
  ok   positive: byte-exact refusal accepted
  ok   positive: non-empty transcript accepted
  ok   positive: staged record accepted
  ok   positive: recall round-trip accepted
  ok   negative: drifted refusal string rejected
  ok   negative: empty transcript => not judgeable
  ok   negative: empty recall does NOT satisfy the probe (no agreement-on-absence)
  ok   negative: absent staging rejected
  ok   negative: FULL gate on an EMPTY SAGE store exits NON-ZERO (rc=1, empty=>INVALID)
    --- full-run negative output (empty SAGE) ---
    jack: <stub>   beast crate: True   SAGE DOWN
      INVALID 1 egress — empty transcript
      INVALID 2 recall/record — SAGE unreachable (http://127.0.0.1:1/health)
      INVALID 4 interaction — SAGE unreachable
    == summary: PASS=0 FAIL=0 BLOCKED=0 INVALID=4 ==
== self-test: ok=9 fail=0 ==
SELF-TEST PASS: the gate cannot pass vacuously (negatives rejected)
```

The last sample is the real thing, not just the engine: it runs the **whole gate** against a stub
jack and an **empty SAGE store** and requires a **non-zero exit** (`INVALID`). A liveness
precondition that is only asserted, never watched to fire, is indistinguishable from one that never
fires.

Exit `0` means every negative was rejected — the gate **cannot** pass vacuously. A `SELF-TEST FAIL`
means it accepted a negative (e.g. a mutated refusal string, or an empty store agreeing with an
empty recall) and has regressed toward agreement-on-absence.

## Dependencies (honest flags — checked at run time)

- **#91 / #92** — the M7 beast + bridge specs. *Landed.*
- **#93** — `jack-beast` (SAGE client, record/staging). *Landed; **recall is NOT implemented*** — see
  non-coverage below.
- **#95** — the egress guard. *Implemented* (`crates/jack-sandbox/src/egress.rs`, MR !106); check 1
  asserts its byte-exact refusal.
- **#94** — the image path (check 3). *In progress (jack-tui).*
- **#108** — the SAGE **recall** wire (jack-core). Check 2 FAILs until this lands — correctly.

The gate is **test-first**: it fails/blocks until the deps land, and it FAILS rather than passing on
its own input (checks are non-vacuous — see below).

## Check 2 — recall is NOT-REPRODUCED (honest non-coverage)

**The client-to-node recall RPC was never captured** (`beast-sage-bridges.md` §6/§7; `jack
--sage-recall` reports *"SAGE node RPC is not observed"*). So a **real** recall round-trip cannot be
exercised, and the gate **does not score it**: check 2 drives the **direct** `jack --sage-recall`
surface and asserts the **full probe** (a random suffix that appears only in the *record* prompt, not
the recall cue) comes back from the **store**. A store that was **never written**, echoes the prompt,
or answers `NOTHING` **FAILs** (verified: `store never written` → FAIL; `prompt echo` → FAIL;
`store with record` → PASS; self-test ok=12).

- If jack-spec's capture of the recall wire does **not** succeed, #90 declares recall
  **not-reproduced** rather than scoring a round-trip — i.e. check 2 stays `FAIL`/`BLOCKED`, never a
  PASS-by-absence.
- The gate's own recall cue is the **prefix only**; the probe's random suffix is never in a prompt
  the gate writes, so the assertion cannot be satisfied by the gate's input (#107).

## NOT COVERED (explicit)

- A **live SAGE recall** round-trip — the RPC is unobserved (above); only the *record/staging* half
  is exercised.
- Adaptive mid-turn **recall** injection into a turn — banner-described, not observed
  (`beast-sage-bridges.md` §6).
- Verification overlay / Stop gate / judge; board curator; parallel workers; capability telemetry
  — banner-described only.
- The **`hunch`** vision-caption protocol/endpoint (only that enabling engages provisioning).
- The **document** bridge (PDF → extracted text) — observed in #11 §3 but not in this gate's
  three-property acceptance; a future addition.
- Fitness reporting / curator invocation request shapes — pending #91.
- Any behavior not pinned in `docs/spec/beast/` or `docs/spec/tools/webfetch.md`.
