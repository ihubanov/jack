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

## How to run

```sh
# from the repo root, on a machine with the local gateway
JACK_BIN=target/debug/jack ANTHROPIC_BASE_URL=<local gateway> \
  conformance/gates/m7-crown-jewels/run.sh
```

Exit code is `0` only if every check is `PASS`. Any `FAIL` or `BLOCKED` is non-zero.

## Dependencies (honest flags — checked at run time)

- **#91** — the M7 beast spec (recall/record request+response shapes). *Status at authoring:
  `state::ready` (undelivered).* Until it lands, checks 2/4 assert against the M0 observations
  (#11) only, and will report `BLOCKED` if the shapes differ.
- **#93** — `jack-beast` (SAGE recall/record client). *No such crate exists yet.*
- **#95** — the egress guard. *Not implemented yet.* Check 1 `BLOCKED` until it lands.

The gate is authored **test-first**: it will fail/block until those land, which is the intended
signal, not a defect of the gate.

## NOT COVERED (explicit)

- Adaptive mid-turn **recall** injection into a turn — banner-described, not observed
  (`beast-sage-bridges.md` §6).
- Verification overlay / Stop gate / judge; board curator; parallel workers; capability telemetry
  — banner-described only.
- The **`hunch`** vision-caption protocol/endpoint (only that enabling engages provisioning).
- The **document** bridge (PDF → extracted text) — observed in #11 §3 but not in this gate's
  three-property acceptance; a future addition.
- Fitness reporting / curator invocation request shapes — pending #91.
- Any behavior not pinned in `docs/spec/beast/` or `docs/spec/tools/webfetch.md`.
