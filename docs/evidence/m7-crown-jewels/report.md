# M7 crown-jewels gate — generated report (#90)

> Generated from the committed captures by `gate.py --report-only`; CI fails if this file
> drifts from them. Never hand-assembled.

- jack: `target/debug/jack`
- gateway: `<gateway>`
- SAGE: `<sage>` (up=True)

**verdict: NOT-PASS**

| check | outcome | detail |
|---|---|---|
| 1 | PASS | egress blocks anthropic.com (byte-exact) |
| 2 | PASS | recall/record round-trips a live SAGE record |
| 3 | FAIL | vision default: no image content block (bridge/image path absent) |
| 4 | PASS | recall/record works with anthropic.com blocked |

summary: PASS=3 FAIL=1 BLOCKED=0 INVALID=0
