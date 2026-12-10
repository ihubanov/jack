# Provenance — provider — #871 the gateway port may not drift back into test endpoints

**Provenance class: `observed` — Jack's own tree, no reference behaviour claimed.** The endpoint
literals in the transport tests are Jack's fixtures, not captured reference behaviour; what is
recorded is that the tree's own gate holds them to the current port.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-10 | **A provider test endpoint must be written at the CURRENT gateway port (`:8080`), and `conformance/gates/gateway-port/scan.py` is what says so.** `gateway-port: GREEN — no stale :9510 on the operative surface; all 9 anchors still carry :8080` with `rc=0`; before the fix the same gate listed exactly four DRIFT hits, all endpoint literals under the #871 transport tests. The gate is not decoration here: the retired port in an endpoint is a live default inside the very test that asserts a connect timeout is retried, so a stale one keeps a retired URL in front of the reader and drifts the fixture away from what the gateway now serves. | `python3 conformance/gates/gateway-port/scan.py --list` → 4× `DRIFT crates/jack-core/src/agent.rs` (a `127.0.0.1` endpoint, two `gw:` endpoints, one `text.contains(":9510/v1/messages")` assertion), then `scan.py` → GREEN rc=0 after re-pointing them. Guarded by the gate on `changes:` (`conformance/gates/gateway-port/scan.py`, job `gateway-port`). | `docs/spec/provider/retry-ladder.md` (transport retry arms) | `conformance/gates/gateway-port/scan.py` |

**Non-coverage:** the gate is a text scan over tracked files, so a port assembled at runtime (a
variable, a joined host:port) is invisible to it. The drift it caught was literal, which is the
shape these fixtures are written in.
