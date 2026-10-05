# M7 crown-jewels gate — generated report (#90)

> Generated from the committed captures by `gate.py --report-only`; CI fails if this file
> drifts from them. Never hand-assembled.

- jack: `target/debug/jack`
- tree commit: `d275e39a4bc16bc1cc2d96934d31e13be3d68090` (the exact tree these runs saw)
- toolchain: `rustc 1.96.1 (cargo +1.96.1; live-transport needs >=1.88 until #111 fully pins, Cargo.toml declares 1.75)` (the rustc the binary was built with; `live-transport` needs >= 1.88 while Cargo.toml declares 1.75 — issue #111)
- gateway: `<gateway>`
- SAGE: `<sage>` (up=True)

**verdict: PASS**

| check | outcome | detail |
|---|---|---|
| 1 | PASS | egress blocks anthropic.com (byte-exact) |
| 2 | PASS | recall round-trips a live SAGE record (direct surface) |
| 3 | PASS | vision: image block on a PNG read, none on a text read (bridge OFF) |
| 4 | PASS | recall/record works with anthropic.com blocked |

summary: PASS=4 FAIL=0 BLOCKED=0 INVALID=0

## Bounds (generated)

- **Bound to tree** `d275e39a4bc16bc1cc2d96934d31e13be3d68090` — this verdict attests the behaviour observed at that commit, not a lesser or later tree.
- **Negative path:** a signed recall against a store that was never written is asserted **at the recall step** (`recall returned no record … empty result`), not on a transport error; the self-test asserts the recall branch was **reached**.
- **Allow is EXPLICIT (not by omission):** the recall client declares its host via `egress::check_allowing(url, [node_host, embed_host])` before every outbound SAGE request, so the embed endpoint is permitted **explicitly** rather than only because nothing denylists it (spec §2.4). The denylist still wins, so a future tightening surfaces as a reasoned egress refusal, not a silent SAGE outage. (Retires the earlier by-omission contingency.)
- **Not covered:** adaptive mid-turn recall injection; verification overlay / judge; board curator; parallel workers; the `hunch` vision protocol; the document (PDF) bridge; and the **beast `SessionStart` memory prefetch** — the reference starts a session **warm**; Jack does not: `BeastSage::session_start` has no callers and no `SessionStart` dispatch exists in `jack-cli`/`jack-core` (#116). Declared here whether or not it is ever wired.
