# Provenance — core — #407: a folded-out subagent report's work state survives in a report record

Observation-backed provenance for the #407 report-ledger fix. Evidence rev is **`c5dde94ca`**, the
code commit on branch `by-jack/407-report-ledger`; every cite below is written as
`path:LINE @ c5dde94ca` and resolves at that rev. Base: `origin/main` **`7549570e3`** (the #669
merge), this branch's merge-base. The merge sha is **pending** (the MR is not merged).

Observed behaviour, from the fleet measurement of session 9917b257 (`#407`, 2026-12-20): the lane
was working a subagent's step-6 corpus job. The subagent's report — which held the four proofs
(a)–(d) and the staged commit — arrived as a background report and was then evicted by a fold; the
lane spent ~50 minutes re-deriving state from the raw transcript because the fresh brief pointed at
the report and nothing in the post-fold request carried it.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the unit tests and the live-loop RED gate
that drives it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **A folded request carries the terminal background reports the turn has received, rebuilt from the live transcript.** `summary` (`crates/jack-core/src/report_ledger.rs:51 @ c5dde94ca`) walks every text block of every message and splits it with `report_unit_spans` (`crates/jack-core/src/agent.rs:18256 @ c5dde94ca`), keeping only units that `carries_a_report` (`crates/jack-core/src/report_ledger.rs:81`) selects — a `[background subagent …]` or `[background shell …]` header and no `[monitor "` line (`monitor_window_description`, `crates/jack-core/src/agent.rs:18289`) — so a live monitor window, which is a progress update rather than a finished report, never enters the record. Identical units are deduped; the newest `MAX_REPORTS = 4` (`:34`) are kept, each `truncate_chars`-bounded to `REPORT_CHARS = 1_200` (`:37`), and `render` (`:86`) writes `<reports>` with an authoritative header, one `- report N: <escaped body>` line per report (escaped through `crate::hooks::escape_frame_tags`, #665), an overflow line when older ones were capped, and a single closing tag. `report_message` (`:41`) returns `None` for a transcript with no terminal report, so no empty block is ever emitted. `append_turn_ledgers` (`crates/jack-core/src/agent.rs:19607 @ c5dde94ca`) appends it as one meta user message **after** the fold, beside the read, progress and findings ledgers, with the witness line `jack-fold: report-ledger sid=… reports=… chars=…`; module declared at `crates/jack-core/src/lib.rs:260 @ c5dde94ca`. | The live-loop RED gate `a_fold_keeps_the_work_state_a_subagent_report_carried` (`crates/jack-core/tests/fold_keeps_report_work_state_407.rs:191 @ c5dde94ca`) — RED on `origin/main` `7549570e3` (`RC=101`, panicking with "the fold dropped the subagent report that held the work state, and nothing took it forward"), GREEN on this branch on the Jetson (`1 passed; 0 failed`, `GATE_RC=0`). Unit `a_terminal_report_renders_with_its_work_state` (`crates/jack-core/src/report_ledger.rs:137 @ c5dde94ca`): the record's header and body carry `PROOFS-A-D-COMPLETE` and the staged-commit text and close exactly once. Unit `a_transcript_with_no_report_has_no_block` (`:150`): no report, no block. Unit `a_monitor_window_is_not_a_report` (`:159`): a `[background shell …] update` carrying a monitor window produces no record. Unit `a_report_cannot_close_the_record_from_inside` (`:170`): a report body containing `</reports>` escapes so the record closes once. The existing `findings_ledger::tests` stayed green (`8 passed; 0 failed`, `FINDINGS_RC=0`), so the ledger set is unchanged by the addition. | — (no reference behaviour reproduced; Jack design) | — |
| 2026-12-21 | **The report-ledger unit suite and the findings-ledger suite were run on the Jetson against this branch's tree** (shipped via `git archive`, extracted to `~/Documents/tmp/407-report-ledger-src`, target `~/Documents/jack-fleet-targets/target-407rl`, under `one-at-a-time`): `report_ledger::tests` `4 passed; 0 failed` (`REPORT_RC=0`), `findings_ledger::tests` `8 passed; 0 failed` (`FINDINGS_RC=0`), RED gate `1 passed; 0 failed` (`GATE_RC=0`). | Jetson run log kept in the session scratch (`407-rl-jetson.log`); `SSH_RC=0`. | — | — |

**Non-coverage / declared limits.** (1) Only terminal reports are recorded — a monitor window is
deliberately excluded, so a live watch's work state is not carried here (its own bound and digest
handle it). (2) The cap keeps the newest four reports; an earlier report from a spawn that emitted
no later one is dropped past that, with an overflow line saying older ones existed. (3) Each body is
quoted at 1 200 chars, so a report whose state sits past that is truncated. (4) The record is built
from the live transcript, like the other ledgers, and appended only when the fold engaged; below the
budget nothing is elided. (5) The gate injects the report as a `Message { is_meta: true }`
value-shaped fixture (the shape `fold_background_reports` builds), not by driving a real subagent to
completion; a change to the report's on-the-wire rendering that keeps the state text would not be
caught. (6) Only the single-report, single-fold case is exercised at the default fold budget for
`WINDOW = 20_000`; repeated folds and the bound-stopped (`bound_note`) report are not covered.
