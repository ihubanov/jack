# M7 crown-jewels gate — generated report (#90)

> Generated from the committed captures by `gate.py --report-only`; CI fails if this file
> drifts from them. Never hand-assembled.

- jack: `target/debug/jack`
- tree commit: `d275e39a4bc16bc1cc2d96934d31e13be3d68090` (the exact tree these runs saw)
- toolchain: `rustc 1.87.0 (17067e9ac 2025-05-09)` (the rustc the binary was built with; `live-transport` needs >= 1.88 while Cargo.toml declares 1.75 — issue #111)
- gateway: `<gateway>`
- SAGE: `<sage>` (up=False)

**verdict: NOT-PASS**

| check | outcome | detail |
|---|---|---|
| 1 | INVALID | egress — empty transcript |
| 2 | INVALID | recall/record — SAGE unreachable (<sage>) |
| 3 | INVALID | vision bridge — empty transcript (png/txt) |
| 4 | INVALID | interaction — SAGE unreachable |
| 5 | INVALID | free lead — no transcript (the Agent background path is not exercised) |
| 6 | INVALID | lead voice — no reply captured (status-class turn not exercised) |

summary: PASS=0 FAIL=0 BLOCKED=0 INVALID=6

## Bounds (generated)

- **Bound to tree** `d275e39a4bc16bc1cc2d96934d31e13be3d68090` — this verdict attests the behaviour observed at that commit, not a lesser or later tree.
- **Negative path:** a signed recall against a store that was never written is asserted **at the recall step** (`recall returned no record … empty result`), not on a transport error; the self-test asserts the recall branch was **reached**.
- **Allow is EXPLICIT (not by omission):** the recall client declares its host via `egress::check_allowing(url, [node_host, embed_host])` before every outbound SAGE request, so the embed endpoint is permitted **explicitly** rather than only because nothing denylists it (spec §2.4). The denylist still wins, so a future tightening surfaces as a reasoned egress refusal, not a silent SAGE outage. (Retires the earlier by-omission contingency.)
- **Not covered:** adaptive mid-turn recall injection; verification overlay / judge; board curator; parallel workers; the `hunch` vision protocol; the document (PDF) bridge; and the **beast `SessionStart` memory prefetch** — **ZERO coverage** of a behaviour the reference has: it starts a session **warm** by prefetching memory on `SessionStart`; Jack never does. `BeastSage::session_start` is **implemented but has no caller**, and no `SessionStart` dispatch exists in `jack-cli`/`jack-core` (#116). Declared plainly — zero coverage, not partial — whether or not it is ever wired.
