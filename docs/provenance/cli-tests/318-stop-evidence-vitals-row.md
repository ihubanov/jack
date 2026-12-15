# Provenance — cli-tests — the `stop-evidence-armed` vitals row (#318)

#318's rule is only worth anything if the stop-evidence store is actually armed at runtime: a rule
that reads back zeroes refuses nothing and reports everything as fine. The row exists to name that
half-wired state, and it is one of the four arms that fire on a **clippy-unreachable** copy-paste —
the first `Self::StopEvidenceArmed` arm matched every later one, so three description strings and two
fix strings were dead code, and `clippy -D warnings` reds on it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | The row is registered in `run_all` between `ceilings-clear-route` and `dense-tier-engaged`, and appears in the pinned registry lists at that same position. Each of the four match arms (`description`, `fix`) exists **once**; the surviving text is the last, most evolved one. With `JACK_REASONING_STOPS` off the row SKIPs with a message naming the switch, so it never gates an install that has not opted in — but it still occupies a registry slot, because a check that vanishes when unset cannot be counted on to be there when set. | The public `pr-gate` run on #326 red at `crates/jack-cli/src/vitals.rs:387, 391, 395` — three arms reported unreachable after the one at `:383`. Registration is proved by the two failure modes the tests own: `a_healthy_stub_stack_passes_every_check_and_exits_zero` failed on `registry size changed, left 25 right 24` (the row reached `run_all`), and `assert_eq!(ids, CHECK_IDS, "the registry order or contents changed")` pins the exact position. | — | — (`crates/jack-cli/tests/vitals.rs`) |
