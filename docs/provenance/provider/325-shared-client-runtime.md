# Provenance — provider / one runtime per transport (#325)

Provenance for the **shared-client lifetime** defect: a sub-agent sharing the lead's provider
failed with `provider transport error: … client error (SendRequest): dispatch task is gone:
runtime dropped the dispatch task`, 11 times in one session, and the retry could never succeed
because the client itself was already dead.

**Jack's own design, not a reference observation.** The defect was reported live (issue #325, bundle
`507e22357`, `jack --debug --continue`, children run one at a time); the mechanism below was read
from the code seam, and the regression gate has **not** been measured yet — its verdict arrives with
this MR's pipeline.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-26 | **A request runtime dies with the request; the client's pooled connections die with it.** `ReqwestTransport::send_inner` ran each request on a freshly built current-thread runtime inside its own thread and dropped that runtime when the body ended. `reqwest`'s client keeps keep-alive sockets in a pool, and hyper drives each pooled connection from a task on the runtime that dispatched it — so the *next* request handed an idle socket by the pool found no dispatch task and failed before any byte reached the gateway. `#320`'s retry sees a transport error and retries, but every retry reuses the same client and therefore the same dead connection. **Jack's own design; no reference behavior was observed.** | Live report in issue #325 (11 occurrences in one session; not a network cut — the client's own background task was gone). Code seam before the cure: `crates/jack-provider/src/live.rs` `send_inner` (`Builder::new_current_thread()` built inside the request thread) beside `with_timeouts` (one `reqwest::Client` shared for the transport's life). | — (no reference behavior; the transport is Jack's own seam) | `crates/jack-provider/src/live.rs` `two_back_to_back_requests_share_one_live_connection` — **verdict pending the first pipeline that compiles it** |
| 2026-10-26 | **The runtime belongs to the transport, so pooled connections keep a live driver across requests.** One multi-thread runtime is built in `with_timeouts` and held as `Arc<Runtime>`; each request thread clones the `Arc` and `block_on`s on it, and the last reference is released on a plain thread when the transport drops (a runtime may not be dropped inside an async context — the same discipline as `jack_dynmem`'s `LiveTransport`). The gate asserts **one accepted socket** across two back-to-back requests, so a cure that merely disabled pooling cannot read as this one. **Jack's own design; no reference behavior was observed.** | Code seam: `crates/jack-provider/src/live.rs` `ReqwestTransport::with_timeouts` (runtime built once), `send_inner` (`Arc::clone` of the transport's runtime, no builder), `impl Drop for ReqwestTransport` (hand-off thread); precedent `crates/jack-dynmem/src/thread_judge.rs` `LiveTransport`/`Drop`. | — (no reference behavior) | `crates/jack-provider/src/live.rs` `two_back_to_back_requests_share_one_live_connection` — **verdict pending** |
