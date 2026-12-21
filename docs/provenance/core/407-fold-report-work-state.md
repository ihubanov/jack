# Provenance — core — #407: a fold dropped the subagent report that carried the work state (RED gate)

Observation-backed provenance for the #407 RED gate that pins a fold dropping a background
subagent report's work state. Evidence rev is **`5d120892f`**, the test-only commit on branch
`by-jack/407-fold-report-state-red`; every cite below is written as `path:LINE @ 5d120892f` and
resolves at that rev. Base: `origin/main` **`7549570e3`** (the #669 merge), which is this
branch's merge-base and the rev the RED was run on. The merge sha is **pending**.

This is a **RED only** — no fix is proposed in this commit.

Observed behaviour, from the fleet measurement of session 9917b257 (`#407`, 2026-12-20): the lane
was working a subagent's step-6 corpus job. The subagent's report — which held the four proofs
(a)–(d) and the staged commit — arrived as a background report and then was evicted by a fold;
the lane spent ~50 minutes re-deriving state from the raw transcript because the fresh brief
pointed at the report ("as I decided earlier") and nothing in the post-fold request carried it.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the live-loop gate that drives it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-20 | **A background subagent report is a harness meta user turn, and nothing re-seats it after a fold puts it in `older`.** `Agent::fold_background_reports` (`crates/jack-core/src/agent.rs:17417 @ 5d120892f`) renders the report through `CompletionNotification::folded` (`crates/jack-core/src/agent.rs:1123 @ 5d120892f`, marker `[background subagent` at `:1099`) and appends it as a `Role::User` message with `is_meta: true` (`:17476 @ 5d120892f`; the comment at `:17475` states it is "never a cue or a pin"). Being `is_meta`, the report is not the live ask and so `#337`'s pin does not carry it; being `Role::User`, the findings ledger — which reads only non-meta `Role::Assistant` text (`crates/jack-core/src/findings_ledger.rs:97 @ 5d120892f`) — can never lift it (`summary` at `:80`, `findings_message` at `:58`). The two post-fold ledgers are appended by `append_turn_ledgers` (`crates/jack-core/src/agent.rs:19568 @ 5d120892f`) and carry paths/ranges/steps and tool names only, never the report's conclusion. So once the report message is in the folded-away region, no carrier re-seats it. | RED gate `a_fold_keeps_the_work_state_a_subagent_report_carried` (`crates/jack-core/tests/fold_keeps_report_work_state_407.rs:191 @ 5d120892f`), run on the Jetson against `7349570e3`-equivalent tree (`origin/main` `7549570e3`): `RC=101`, panicking at `:278` — *"the fold dropped the subagent report that held the work state, and nothing took it forward (pinned, or in the fold summary)"*. The post-fold request printed there carried the recall attachment (`<recalled-memory>`, the unrelated stub hit), the re-seated live ask, and `<read-ledger>` — and no `WORK_STATE` (`PROOFS-A-D-COMPLETE staged-commit-token=QZ-407-STAGED workflow-edit-pending`, `:32 @ 5d120892f`). Half one had already passed: the fold engaged (`folded.len() < 20` against a 30-message transcript, `:266 @ 5d120892f`), so the survival assertion is not vacuous. The fixture's recall stub `UnrelatedRecall` (`:154 @ 5d120892f`) deliberately returns an unrelated hit so invariant 3 allows the fold, but never the state itself. | — (no reference behaviour reproduced; Jack design) | — (RED gate; no fix fixture yet) |

**Non-coverage / declared limits.**

- The gate pins **only** that the report's work state is absent from the post-fold request today.
  It does not choose between the two allowed fixes the brief names (a pin on the report, or its
  state kept in the fold summary), so it will go green under either.
- The report is injected directly as a `Message { is_meta: true }` value-shaped fixture (same
  shape `fold_background_reports` builds), not by driving a real subagent to completion; a change
  to the report's on-the-wire rendering that keeps the state text would not be caught.
- Only the single-report, single-fold case is exercised at the default fold budget for
  `WINDOW = 20_000`; repeated folds, monitor (`[background shell`/`[monitor`) reports, and the
  bound-stopped (`bound_note`) report are not covered here.
- This is a RED gate: it does **not** verify that a change to `crates/jack-dynmem` or to the fold
  keeps the existing `#573` planted-content/decision gates green — that is the fix's job.
- The live-lane 50-minute re-derivation was read from the fleet measurement note, not
  independently re-measured in this session.
