# M7 crown-jewels gate — generated report (#90)

> Generated from the committed captures by `gate.py --report-only`; CI fails if this file
> drifts from them. Never hand-assembled.

- jack: `/tmp/tmp.UM2d1DPnHT/jack`
- gateway: `http://127.0.0.1:1`
- SAGE: `http://127.0.0.1:1/health` (up=False)

**verdict: NOT-PASS**

| check | outcome | detail |
|---|---|---|
| 1 | INVALID | egress — empty transcript |
| 2 | INVALID | recall/record — SAGE unreachable (http://127.0.0.1:1/health) |
| 3 | INVALID | vision bridge — empty transcript |
| 4 | INVALID | interaction — SAGE unreachable |

summary: PASS=0 FAIL=0 BLOCKED=0 INVALID=4
