# Provenance — cli tests — a scripted stub routes the judge by payload, not by path (#283)

**Observed on the running suite.** `#501` and `#306` went red twice with the same signature — a
scripted turn never announced, or announced one answer late — and the two stubs were not the cause in
either case.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | **A stub recognises the stop-axis judge by the `answer_checks` tool in the request body, not by the path.** `#278` moved the judge off `POST /v1/judge` onto the **main route**: with no judge URL named, the verdict is forced through an `answer_checks` tool on the turn's own `POST /v1/messages`. Every stub keyed the guard on the path (`.contains("/v1/judge")`), so the judge request fell through to the model-turn arm, was answered as a scripted turn *and consumed an index* — after which every later answer is served one turn early, and the assertion fails far from its own subject ("the held run never announced a relay turn"). The `/v1/judge` arm is kept for an explicitly configured judge URL. | The repeated failure on `background_child_debug_501.rs` and `background_relay_306.rs` at `897a572e1b`, plus the routing change in `crates/jack-dynmem/src/judge.rs` (`judge_config_with` borrowing `JACK_BASE_URL`). One shared `common::is_judge_request` replaces the per-stub predicates across 41 sites and the two local ones (`tui_pty::is_judge_request`, `sage_turn`'s byte search), so the fix cannot be applied stub by stub and lost the same way again. | — (no reference page) | — (the suite is its own fixture) |
| 2026-12-14 | **The default judge answer for a stub stays the fail-open `{}`.** `common::judge_empty_reply` reproduces byte-for-byte what the arms returned before, so a stub that is not measuring verdicts keeps the checks unjudged and only the path-to-index routing changes. `common::judge_reply_for` is the separate opt-in for a stub where a real verdict *is* the subject, and echoes one in-range probability per check id taken from the request's own forced schema — an unmatched id is discarded exactly as an empty body is. | Both helpers work off the same discriminator as the routing, so "is this the judge" cannot drift between the answer and the guard. The echoed-id rule comes from the judge reading its verdict out of `tool_use.input`; anything else made it wait out its full 20 s timeout and report the reply unusable. | — | — |
| 2026-12-14 | **A path-only stub handler must join the body in.** `Stub::serve` in `vitals.rs` hands the handler `(path, body)` separately, so passing `target` alone silently disabled the body half of the check; those four sites pass `"{path}\n{body}"`. The same applied to the three `.split_whitespace().nth(1)` extractions (`gate_intent_731`, `graph_subtask_status_723`, `gate_attempts_646`), which kept only the request line. | A helper that keeps a path arm looks correct while being unreachable — the failure mode this fragment exists to prevent. Read off each call site's own signature rather than assumed uniform. | — | — |

**Observed vs unobserved.** *Observed*: every converted call site compiles and states the body half
of the discriminator. *Unobserved*: the `jack-cli --features live-transport` suite green — its tally
is the close on this fragment, and nothing here claims it before that run reports.

**Non-coverage.** This does not touch how often the judge runs or what it decides; `#286` (the
refusal text) is independent and waits for green here.
