# M7 crown-jewels gate — generated report (#90)

- generated: 2026-10-05T00:53:16.181884+00:00
- jack: `target/debug/jack`
- gateway: `http://172.30.40.9:9510`
- SAGE: `http://127.0.0.1:8099/health` (up=True)

**verdict: NOT-PASS**

| check | outcome | detail |
|---|---|---|
| 1 | PASS | egress blocks anthropic.com (byte-exact) |
| 2 | FAIL | record: no staging result |
| 3 | FAIL | vision default: no image content block (bridge/image path absent) |
| 4 | FAIL | interaction: block=True record=False |

summary: PASS=1 FAIL=3 BLOCKED=0 INVALID=0
