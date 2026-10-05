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
| 2 | FAIL | SAGE recall NOT implemented (recall wire unobserved, spec §7) |
| 3 | FAIL | vision default: no image content block on a PNG read (image path absent) |
| 4 | FAIL | interaction: block=True record=False |

summary: PASS=1 FAIL=3 BLOCKED=0 INVALID=0
