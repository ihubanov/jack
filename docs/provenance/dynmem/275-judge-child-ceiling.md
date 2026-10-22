# Provenance — dynmem — the judge-child test's wait is a CEILING, not a budget (#275)

**Jack's own test contract; there is no reference observation to pin.** The judge child is
operator-authored (#224, `224-judge-mode.md`), so the clean-room discipline is not engaged. What
#275 fixes is the *test's* timing contract, not the transport: the fail-open path was already
correct and is still pinned by `a_timeout_is_fail_open_and_drops_the_child`.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-22 | **A slow runner must DELAY the happy-path judge test, not fail it.** `the_child_stays_warm_and_reaches_the_live_judge` passed a literal `5_000` ms to `LibraryTransport::judge`. The fake child answers in milliseconds, so that literal was a budget measured against the runner's scheduling, not against the child; under load the transport failed open (`None`) and the `expect("the fake child answers")` panicked. The test now passes `ANSWER_CEILING_MS = 120_000` and names the **ceiling** in its panic, so a genuine hang still reds (fail-open at the ceiling, assert fires) while a loaded runner merely delays it. | Issue #275, measured red on main `683b9141` (pipeline `5510`, job `67894`): `judge_child::tests::the_child_stays_warm_and_reaches_the_live_judge ... panicked at ...: the fake child answers`, while `a_timeout_is_fail_open_and_drops_the_child` passed in the same binary at the same moment — the sibling is the discriminator that this is a wait-budget race, not a service dependency and not a broken fail-open path. The control is `judge_child::tests::a_stall_longer_than_the_old_budget_is_absorbed`: a child that sleeps 6 s — longer than the old 5 s budget — is answered inside the ceiling, so reverting the ceiling to the old budget reds that case on its own assertion. | — (Jack-only) | — (unit fixtures) |
