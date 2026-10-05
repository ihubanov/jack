# M7 crown-jewels gate — generated report (#90)

> Generated from the committed captures by `gate.py --report-only`; CI fails if this file
> drifts from them. Never hand-assembled.

- jack: `target/debug/jack`
- tree commit: `d27a034e4ddb7af603249d2c7bf4b268caf562f8` (the exact tree these runs saw)
- gateway: `<gateway>`
- SAGE: `<sage>` (up=False)

**verdict: NOT-PASS**

| check | outcome | detail |
|---|---|---|
| 1 | INVALID | egress — empty transcript |
| 2 | INVALID | recall/record — SAGE unreachable (<sage>) |
| 3 | INVALID | vision bridge — empty transcript (png/txt) |
| 4 | INVALID | interaction — SAGE unreachable |

summary: PASS=0 FAIL=0 BLOCKED=0 INVALID=4

## Bounds (generated)

- **Bound to tree** `d27a034e4ddb7af603249d2c7bf4b268caf562f8` — this verdict attests the behaviour observed at that commit, not a lesser or later tree.
- **Negative path:** a signed recall against a store that was never written is asserted **at the recall step** (`recall returned no record … empty result`), not on a transport error; the self-test asserts the recall branch was **reached**.
- **Contingency:** a recall PASS rests on the embed host being permitted **by omission** (the reproduced guard is a denylist with **no allow-list**); it is protected only once the recall client declares its host via `egress::check_allowing(url, [host])` (spec §2.4).
- **Not covered:** adaptive mid-turn recall injection; verification overlay / judge; board curator; parallel workers; the `hunch` vision protocol; the document (PDF) bridge.
