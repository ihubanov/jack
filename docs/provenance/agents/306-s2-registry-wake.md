# Provenance — agents / registry wake for the relay (#306 S2)

Provenance for the **one wake decision point** the #306 build contract (note 15456, R1) requires.
`docs/provenance/agents/306-report-relay.md` records S1's declared divergence: S1 woke the drivers
from `NotificationChannel::on_report`, while R1 names `TaskRegistry`. This fragment records the S2
correction.

**Jack's own design, not an observation.** No reference execution produced the row below. The
evidence is the code seam plus the unit test that watches the callback fire per transition.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-24 | **Exactly one wake decision point: `TaskRegistry`.** `TaskRegistry::on_change` installs a runtime-agnostic callback that `register` and `finish` fire; both drivers install a `Notify::notify_one` on it (`crates/jack-cli/src/interactive.rs`, `crates/jack-cli/src/turn.rs::prepare`). `NotificationChannel::on_report` and its waker field are **removed** — the channel is a pure report queue, so a relay cannot be decided in two places. The background dispatcher deposits the report **before** `tasks.finish`, so the single wake observes a non-empty queue instead of racing it and sleeping until the next unrelated event. **Supersedes the S1 row's `on_report` cite** in `docs/provenance/agents/306-report-relay.md`: the S1 behavior (idle wake, relay, queue-not-consumer) is unchanged; only its wake source moved. **Jack's own design; no reference behavior was observed.** | `crates/jack-core/src/agent.rs` `the_registry_is_the_one_wake_point` (register → 1 wake; `channel.notify` → no wake; `finish` → 2nd wake; the report is still queued); `crates/jack-cli/src/subagents.rs` `RuntimeDispatcher::dispatch` (notify then finish); `crates/jack-cli/src/interactive.rs` and `crates/jack-cli/src/turn.rs` (both install on the registry). | `docs/spec/agents/orchestration.md` §1, §4.1, §7 invariant 9; `docs/provenance/agents/306-report-relay.md` | — (no reference behavior reproduced) |
