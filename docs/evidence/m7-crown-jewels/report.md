# M7 crown-jewels gate — generated report (#90)

> Generated from the committed captures by `gate.py --report-only`; CI fails if this file
> drifts from them. Never hand-assembled.

- jack: `target/debug/jack`
- tree commit: `60090337b354b2148a31c2f2a881b15a7713ffad` (the exact tree these runs saw)
- gateway: `<gateway>`
- SAGE: `<sage>` (up=True)

**verdict: NOT-PASS**

| check | outcome | detail |
|---|---|---|
| 1 | PASS | egress blocks anthropic.com (byte-exact) |
| 2 | FAIL | SAGE recall NOT implemented (#108: wire captured, not yet wired) |
| 3 | PASS | vision: image block on a PNG read, none on a text read (bridge OFF) |
| 4 | PASS | recall/record works with anthropic.com blocked |

summary: PASS=3 FAIL=1 BLOCKED=0 INVALID=0
