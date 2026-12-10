# Provenance — sage — #831 the live write gate settles on the main route

**What was already true when this part started.** The rule and its wiring were on `origin/main`
before this branch: `SageMemorySink::settle_holds` (`crates/jack-cli/src/sage.rs:2317`) builds the
main route with `second_opinion_fn(true)` and hands it to `settle_held_items` (`sage.rs:4875`),
which calls `gate_verdict_reasoned` (`sage.rs:4890`). Rule 1 — route the gate's verdict to the main
route — therefore needed no new production code. Confirmed by `git log origin/main..HEAD` being
empty and `git grep` on `origin/main` finding both symbols. The branch is level with main.

**The two tests the brief names already existed and already passed.** `sage.rs:8092`
(`a_local_miss_the_main_route_calls_lasting_is_accepted_not_rejected`, p=0.10 rejected by the local
judge and accepted on the route's `lasts`), `sage.rs:8129`
(`an_unreachable_main_route_holds_the_write`), and the sibling `a_reject_needs_the_main_route_to_say_not_lasting`
(`sage.rs:8109`). Observed, not assumed: each ran alone on the Jetson and reported `1 passed`,
rc=0 (`831-gate-tests2.log:108/128/148`). They were introduced by `4a0c95964` (2026-12-07).

**What was genuinely missing, and is what this branch adds.** All three of those call
`gate_verdict` — the pure RULE. Nothing exercised `settle_held_items`, the function a turn end
actually calls, so nothing proved the verdict is WIRED to the node: that an accept reaches the
`decide` callback, or that a hold does not. Added two tests, `live-transport`-gated like the path
itself: `an_unscored_row_is_settled_on_the_route_and_the_accept_is_applied` (a `p_yes` of 0 row —
the shape the queue gives a row the judge never scored — is accepted, `decide` is called once with
`ReviewDecision::Accept` and a note naming the arm) and
`a_route_that_cannot_answer_leaves_the_live_row_held_and_unsent` (route `Unavailable`: nothing is
applied, and the line carries "the route is down"). Both pass, `1 passed` each, rc=0
(`831-gate-tests3.log:234/378`).

**The harness detail worth keeping.** `jack-cli` has no library target, so `cargo test -p jack-cli
--lib <name>` fails with *"no library targets found"* before running anything; the target is
`--bin jack`. A runner that silently reports rc=101 for that reason looks like a test failure.

**Not observed.** No live node was driven — both new tests use a closure for the route and a
callback in place of the HTTP `decide`, exactly as the function was split to allow. Also unmeasured:
the real per-write rate of route `Unavailable`, and how many writes the rule actually drains that
the old local-judge gate held.

Fine-grained observation of the code and the two runs above; no oracle source read.
