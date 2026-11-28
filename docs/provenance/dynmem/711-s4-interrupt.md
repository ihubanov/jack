# Provenance — dynmem — the companion's interrupt, and the bound that it never touches the answer (#711 S4)

**Jack's own design, graded against the spec's own bound.** S4 adds no reference behaviour to port:
its contract is `docs/spec/dynmem/companion.md` §3 (interrupt is reserved for mid-turn work, never
the final answer; "that is the operator's bound and it is absolute") and the S4 stage row at
`:242` ("interrupt for mid-turn work only (T4 among the triggers)", done when the A/B shows the
answer-never-interrupted bound proven). The reference `node dist/cli.mjs` has no companion, so
there is nothing to observe on it and no conformance fixture to capture. What is pinned instead is
that each arm can go RED, and — for the bound, the one thing §3 forbids breaking — that the answer
still arrives.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-28 | **An ignored steer escalates to exactly one interrupt, and the answer still arrives (#711 S4).** T1 fires, the steer is delivered on the next provider request, and the same failure returns behind a directive the model has already been given — the escalation's entire precondition, reachable on a scripted gateway. The first firing must still ride as one steer (`steers == 1`, so the escalation is a SECOND action and not a replacement), the repeat must escalate (`interrupts == 1`), and nothing downgrades to an advise. **The bound is asserted first, on every escalated arm:** the interrupt is lead-attributed, so it cancels nothing and the model's answer must still be in stdout; an arm that ended without it means the interrupt withheld the user's answer. `s4_arms_without_s3_and_still_escalates` pins the arm site's OR — interrupt on with steer off must still escalate, so S4's evidence cannot depend on S3 also being on. | Jack-internal: three `CARGO_BIN_EXE_jack` arms in `crates/jack-cli/tests/companion_steer_711.rs` against a scripted mock gateway (no egress), green on the Jetson with the `live-transport` feature (11 passed, 0 failed) | `docs/spec/dynmem/companion.md` §3 (the interrupt bound), §8 S4 row | — (inline scripted arms, no conformance fixture) |
| 2026-11-28 | **The switch gates it, and OFF restores S3 byte for byte (#711 S4).** `s4_off_leaves_the_ignored_steer_suppressed` runs the identical script and identical S3 switch with `JACK_COMPANION_INTERRUPT` absent: the first firing still steers once, nothing is counted as an interrupt, and the ignored repeat is held as SUPPRESSED — the exact count the interrupt replaces. Gating on the script alone would prove nothing, and asserting `suppressed >= 1` stops the control passing on a script that never repeated at all. The switch defaults OFF, so this is what every existing turn still does. | same arms, OFF contrasted against the identical ON script | `docs/spec/dynmem/companion.md` §8 (`JACK_COMPANION_INTERRUPT`, default OFF) | — (inline scripted arms) |

**Non-coverage:** no A/B yet. The stage's stated exit criterion (`:242`) is an A/B on passes and
time, which needs a built binary, a live node and a model endpoint — none of which exist in CI. This
row pins the *mechanism* and the bound; the pass difference is unmeasured until the S2+S3+S4 arm is
run, and `conformance/ab/flag-gated/PROTOCOL.md` is its pre-registration.
