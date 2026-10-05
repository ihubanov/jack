# M7 crown-jewels gate — generated report (#90)

> Generated from the committed captures by `gate.py --report-only`; CI fails if this file
> drifts from them. Never hand-assembled.

- jack: `target/debug/jack`
- tree commit: `805f6e8182c1225b68e3346558b0d47c2a4f5fc0` (the exact tree these runs saw)
- gateway: `<gateway>`
- SAGE: `<sage>` (up=True)

**verdict: NOT-PASS**

| check | outcome | detail |
|---|---|---|
| 1 | PASS | egress blocks anthropic.com (byte-exact) |
| 2 | FAIL | SAGE recall NOT implemented (#108: wire captured, not yet wired) |
| 3 | FAIL | vision default: no image content block on a PNG read (image path absent) |
| 4 | PASS | recall/record works with anthropic.com blocked |

summary: PASS=2 FAIL=2 BLOCKED=0 INVALID=0
