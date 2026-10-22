# Provenance — dynmem — the report-back gate (#223)

**Ported from the operator's own code, not from the running reference.** The report-back gate is the
operator-authored `reportBackGate.ts` + turn-end seam in claude-local's `dynmem/` tier
(operator-authored, not vendor-forked), so Jack's clean-room discipline is not engaged; there is no
reference observation to pin. The exact check **wording** is Jack's own (the operator's string is not
readable from here); the check's *shape* — a tailored yes/no content judgement with the near-miss
declared in `no_if` — is the sanctioned pattern the tier's other checks use.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **A tool-free turn driven by a finished background *work* report must report the outcome, or the gate forces exactly one more turn.** When the lead drains a finished child's report ([`CompletionNotification`]) at the top of a turn, and its final message does not tell the user the outcome, a dedicated content judge ([`report_back_check`]) decides, and a miss injects a single user-role nudge that re-drives the turn — at most **once per folded report**. | Ported from the operator's `BEAST_SAGE_REPORTBACK`; graded by `agent::tests::report_back_gate_forces_exactly_one_more_turn_when_unreported` (the acceptance artifact, asserted at the CHILD seam — the forced request's last user turn carries the nudge) and `agent::tests::report_back_gate_does_not_fire_when_the_outcome_was_reported`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-20 | **A content judgement, not a keyword match.** The check asks whether the final message *conveys what the work produced and whether it succeeded*; its `no_if` names the near-miss — a message that only acknowledges the work or says it is "done" without stating the outcome is a **no**. | Issue #223 contract ("a **content** judgement, not a keyword match"); graded by `thread_judge`'s `report_back_check` wording and the gate tests above. | — | — (unit fixtures) |
| 2026-10-20 | **Fail-open, main-thread only, once per report.** The gate is inert unless armed, this is the main thread (invariant 1), and the judge answers `Some(false)`; an unreachable judge or an unanswered check (`None`) never forces a turn. The switch is Jack's own name, **default ON**: `JACK_DYN_MEM_REPORTBACK` (the counterpart of the operator's `BEAST_SAGE_REPORTBACK`, #153 class 2) — absent/empty enables, only an explicit falsy value opts out. | The #223 contract + the tier's fail-open floor; graded by `agent::tests::report_back_gate_is_fail_open_when_the_judge_is_unreachable`, `agent::tests::report_back_gate_refuses_a_sub_agent`, `agent::tests::report_back_gate_is_inert_without_a_fold`, and `agent::tests::report_back_verdict_interpretation_is_pure`. The env chain is `JACK_`-only (`jack_config::tests::env_key_chains_are_jack_only`). | — | — (unit fixtures) |

**Non-coverage (#223).** The gate fires only on the **one** finished-work source Jack has today — a
background sub-agent's [`CompletionNotification`] (`is_error` = completed/failed). The issue's other
named source, a **teammate/peer** message, is not yet injected into a turn at all (a peer message is
journaled as a chain root, `session.rs`), so there is no fold for the gate to key on; that source
lands with whatever wires the teammate inbox into the live turn. The "fire only on finished work, not
an idle/heartbeat ping" filter is therefore **vacuous today by construction** — no idle/heartbeat
notification type exists — and becomes load-bearing only when such a source appears.
| 2026-10-22 | **The folded report survives intervening tool rounds.** The gate keys on a `pending_report` drained at the fold seam, not on the immediately preceding turn: a report followed by a tool call and then a silent final turn is exactly the swallow the gate exists to prevent. The report is consumed (taken) only when a tool-free turn is judged, so it can never be judged twice, and two reports folded before the judgement compose in order. | Issue #223 contract; graded by `agent::tests::report_back_gate_survives_a_tool_call_between_the_fold_and_the_final_turn`. | — | — (unit fixture) |
