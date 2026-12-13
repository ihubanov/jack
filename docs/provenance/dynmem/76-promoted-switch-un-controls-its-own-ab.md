# Provenance — a promoted switch un-controls the A/B that was built around it (#76)

**Measured, not ported.** The claim is about *this tree's* default resolution, so it is settled by
running the shipped binary twice with one variable changed and reading the debug log — not by
reading a source tree.

The #76 flip moved 37 experimental switches to `proven`/`on`. Two of them are answers to the recall
the #699 stage-1 prefetch exists to provide, so promoting them silently disarmed stage 1's own A/B.

Run on `jetson-agx-orin`, `crates/jack-cli/tests/memory_prefetch_699.rs`, function
`the_prefetch_arms_the_binary_and_the_request_is_unchanged`, one test invocation per row. Each row
was made observable by temporary `jack-prefetch:` probe lines at the reader's short-circuits, the
launch gates and both ends of the produce thread; those probes were removed afterwards except the
`produce-failed` one, which is kept.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | **With #76's new defaults and nothing declined, the prefetch slot is never reached.** The OFF assertion fails first: a `jack-prefetch: recall … result=fallback` line appears although `JACK_MEMORY_PREFETCH` is declined, because `env_remove` — correct while the switch was default-OFF — now means ON. Removing the variable is no longer declining it. | One run; the OFF arm's own "must be silent" assertion fired on a `result=fallback` line. | — (measurement) | — |
| 2026-12-13 | **Declining the switch explicitly is still not enough: another promoted switch answers first.** With `JACK_MEMORY_PREFETCH=0`, the produce runs every round (`worker-started` 11×, `worker-done ok=true` 10×) but the reader takes the hot set on 10 of 11 recalls and reaches the prefetch slot once, so every admission is `result=fallback reason=no-answer`. The produce is working the whole time — a fallback-only log is not evidence the prefetch is dead. | Probes on every reader short-circuit, every launch gate, and both produce ends: `enter` 11 / `reader-hot-set-answered` 10 / `reader-take` 1; no launch gate ever fired. | — | — |
| 2026-12-13 | **`admit_hot_set` runs BEFORE the prefetch slot and returns outright**, so a live warm set masks stage 1 completely. Two independent switches satisfy it: `JACK_MEMORY_HOTSET` (via `hotset_armed && memory_hotset`) **or** `JACK_COMPANION_MEMORY` alone, which arms #711's duty (`hotset_live` is `companion_memory.is_some() \|\| (…hotset pair…)`). Declining only `JACK_MEMORY_HOTSET` changes nothing — 10/11 still answered from the set. | Two runs differing only in the third variable: hotset-only decline kept `reader-hot-set-answered` at 10; adding the duty decline moved every recall to `reader-take`. | — | — |
| 2026-12-13 | **Both declines together restore the arm: the test passes**, so the control it claims is a control again. A stage-1 A/B must decline *both* stage-2 selectors in both arms or it silently measures stage 2. | `cargo test … --test memory_prefetch_699 -- the_prefetch_arms… --exact` → `test result: ok. 1 passed; 0 failed`. | — | — |

## What the code keeps

`self.ready` is only written on a successful produce. A producer thread that **panics** released the
in-flight guard and published nothing, and nothing on the log said so — indistinguishable from "the
worker never ran" versus "it ran and died". The publish is now a `match` whose `Err` arm logs
`jack-prefetch: produce-failed <payload>` (`crates/jack-core/src/agent.rs`, the prefetch worker),
downcasting the panic payload to `String`/`&str` because a `Box<dyn Any + Send>` has no `Display`.
The behaviour is unchanged; only the failure becomes visible.
