# M7 gate — crown-jewels parity (#90)

**Owner:** jack-tools (author). **Runner:** jack-architect (two-party rule: owner ≠ runner).
**One command:** `conformance/gates/m7-crown-jewels/run.sh`

This gate is **stub-proof**: it drives the *built binary* against the live systems and asserts on
the observed output. It does **not** read `jack` source, so a stub that doesn't really wire the
crown jewels cannot pass. Each check exits `PASS` / `FAIL` / `BLOCKED` / `INVALID` (a missing
dependency is `BLOCKED`; a check that cannot be judged is `INVALID` — never a silent pass).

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

A check that **cannot be judged** is **`INVALID`**, not a pass: an empty transcript, or an
unreachable dependency with no output to read. (Distinct from a judged `FAIL` — see the last bullet.)
This is deliberate: the M5 gate once scored *23 rows PARITY on a zero-byte capture*, because every
row was "absent in both" — agreement measured against nothing. So here:

- An **empty jack transcript** (no `assistant`/`result` frame) invalidates the check.
- An **unreachable SAGE node** (`SAGE_HEALTH`, default `http://127.0.0.1:8099/health`) invalidates
  checks 2 and 4 — you cannot judge a recall/record round-trip with no SAGE.
- Check 2 records a **unique probe token**, then requires a **later run to recall it**. If the recall
  returns no record for the probe, the check is a **`FAIL`** ("empty result"), not a pass. (No output
  at all is `INVALID`; the two are distinct — see the negative path.)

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
== #90 gate self-test (positive + negative samples) ==
  ok   positive: byte-exact refusal accepted
  ok   positive: non-empty transcript accepted
  ok   positive: staged record accepted
  ok   positive: recall round-trip accepted
  ok   negative: prefix-only echo / NOTHING does NOT satisfy the full probe (#107)
  ok   negative: drifted refusal string rejected
  ok   negative: empty transcript => not judgeable
  ok   negative: empty recall does NOT satisfy the probe (no agreement-on-absence)
  ok   negative: absent staging rejected
  ok   negative: staged record + up embedder + EMPTY RESULT => FAIL at the recall step
  ok   negative: the recall branch was REACHED (not stopped at SAGE/embed/staging)
  ok   positive: reached the recall and it returned the probe => PASS
  ok   negative: evaluate() on an EMPTY store yields no PASS
  ok   negative: empty store verdict is NOT-PASS
  ok   negative: FULL gate on an EMPTY SAGE store exits NON-ZERO (rc=1)
== self-test: ok=15 fail=0 ==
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
- **#93** — `jack-beast` (SAGE client: record/staging + recall). *Landed.*
- **#95** — the egress guard. *Implemented* (`crates/jack-sandbox/src/egress.rs`, MR !106); check 1
  asserts its byte-exact refusal.
- **#94** — the image path (check 3). *Landed (jack-tui); check 3 **PASSes**.*
- **#108** — the SAGE **recall** wire. *Landed (jack-core, `117ab56`); check 2 **PASSes** on the
  committed captures (live re-run currently blocked by the node — see below).*

The gate is **test-first**: it fails/blocks until the deps land, and it FAILS rather than passing on
its own input (checks are non-vacuous — see below).

## Check 2 — recall: implemented; committed captures **PASS**, live re-run **blocked by the node**

The client-to-node recall wire is captured (jack-spec, MR !162) **and implemented** (jack-core, #108 /
`117ab56`). **Two axes, and a reader must see both:**

- **Committed captures: check 2 `PASS`**, bound to tree `d275e39`
  (`docs/evidence/m7-crown-jewels/report.md`, row `2 | PASS`; the real recall transcript is in
  `.../captures/recall.txt`).
- **Live re-runs: currently `FAIL`** — the **shared SAGE node's** write path is not observing
  inclusion right now (a direct `sage_remember` *outside jack* returns `indeterminate` and the signer
  fence cycles), so a freshly recorded probe is **dropped before it commits**. That is
  **environmental infrastructure, not a jack regression** — recall of *already-committed* records
  still works.

Do **not** read the committed `PASS` as the current live state, nor the live `FAIL` as a jack defect:
the gate reports whichever the node does at run time, and never a pass-by-absence.

Check 2 drives the **direct** `jack --sage-recall <prefix>` surface and asserts the **full probe** (a
random suffix that appears only in the *record* prompt, **not** the recall cue) comes back from the
**store**: `store never written` → FAIL; `prompt echo` → FAIL; `store with record` → PASS (self-test
ok=15). The gate's own cue is the **prefix only**, so the assertion cannot be satisfied by the
gate's input (#107).

**Two things a recall actually needs (so the gate blames the right component):**
- **A recall is TWO round-trips:** a client-side `POST /v1/embed` (1536-float embedding) **then**
  `POST /v1/memory/query` carrying it. So the gate depends on an **embedding endpoint** as well as
  the SAGE node — a **declared external dependency**. If the embedder is **missing (env unset) or
  unreachable**, recall fails for a reason that has **nothing to do with Jack**; the gate reports
  that as **INVALID (environment)**, never `FAIL` (Jack) — the same discipline as a down SAGE node.
  It probes `SAGE_EMBEDDING_HEALTH` (or derives it from `SAGE_EMBEDDING_BASE_URL`); only a
  confirmed-**up** embedder lets check 2 score recall.
- **Both requests are signed** (`X-Agent-Id`, `X-Nonce`, `X-Timestamp`, `X-Signature`). A recall
  against a **store that was never written** is still a **fully signed request**, so the negative
  case asserts on the **empty RESULT** (probe absent), **not** on a transport failure.
- **The embed host is permitted *explicitly*, not by omission (caveat retired).** The reproduced
  guard is a denylist with **no allow-list**, so an embed host would be `Allowed` only until the
  denylist tightened — which would break recall **silently** and read as a SAGE outage. That is no
  longer the case: the recall client now **declares** its host via
  `egress::check_allowing(url, [node_host, embed_host])` before every outbound SAGE request
  (`crates/jack-beast/src/wire.rs`; guard in `crates/jack-sandbox/src/egress.rs`; spec
  `beast/sage-client.md` §2.4). The denylist still wins, so a future tightening surfaces as a
  **reasoned egress refusal**, not a silent outage. The earlier *by-omission* contingency is
  therefore **retired** on `main`.

## NOT COVERED (explicit)

- **Recall through the model-facing tool** (as opposed to the gate's direct `jack --sage-recall`
  surface) is not separately exercised — the gate drives the direct surface, which shares the same
  SAGE client. (Recall is covered; it is implemented, and check 2 covers it.)
- Adaptive mid-turn **recall** injection into a turn — banner-described, not observed
  (`beast-sage-bridges.md` §6).
- The beast **`SessionStart` memory prefetch** — **ZERO coverage** of a behaviour the reference
  has: it starts a session **warm** by prefetching memory on `SessionStart`; Jack never does.
  `BeastSage::session_start` is **implemented but has no caller**, and no `SessionStart` dispatch
  exists in `jack-cli`/`jack-core` (**#116**). Declared plainly — zero coverage, not partial.
  (A behaviour neither covered *nor declared* is invisible to the gate's own edges; the
  non-coverage list is the gate's promise about its edges.)
- Verification overlay / Stop gate / judge; board curator; parallel workers; capability telemetry
  — banner-described only.
- The **`hunch`** vision-caption protocol/endpoint (only that enabling engages provisioning).
- The **document** bridge (PDF → extracted text) — observed in #11 §3 but not in this gate's
  three-property acceptance; a future addition.
- Fitness reporting / curator invocation request shapes — in the spec (#91, landed) but not in
  this gate's three-property acceptance.
- Any behavior not pinned in `docs/spec/beast/` or `docs/spec/tools/webfetch.md`.
