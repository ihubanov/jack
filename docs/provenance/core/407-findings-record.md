# Provenance — core — #407: the turn's conclusions survive the fold in a findings record

Observation-backed provenance for the #407 findings-record fix. Evidence rev is **`d7c175ff5`**, the
code commit on this branch; every cite below is written as `path:LINE @ d7c175ff5` and resolves at
that rev. Base: `origin/main` **`87cd2be95`** (the `!593` merge of `by-jack/590-stop-confirm`), which
is this branch's merge-base. The merge sha is **pending** (the MR is not merged).

Observed behaviour, from the measured lane in #407
(a local debug log of ~17 MB / 148k lines): 3 real content-dropping folds
(log lines 141, 171, 201 — `jack-fold: folded ... older=16231 tail=153`, then `older=16304 tail=84`,
cap 100000 → 50000), 749 `step=shape-request(fold)` passes, and **153 `Read` against 1 `Write`**. The
post-fold request carried the synthetic tail plus two ledgers, and neither one carried a fact:
`<read-ledger>` records paths, ranges and steps, `<progress-ledger>` records tool names, ≤160-char
arguments and `→ ok` / `→ failed`. What the turn *concluded* — the number it locked, the line it
cited, the decision it reached — lived only in its own assistant text, which was in the folded rows.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the unit and live-loop tests that drive it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | **A folded request carries the turn's findings after the round that stated them is evicted.** A finding is a line of the turn's **own assistant text** that anchors to a concrete repo line (`path:NNN`): `candidate_lines` (`crates/jack-core/src/findings_ledger.rs:128 @ d7c175ff5`) splits each assistant text block, `refs_in` (`:136`) pulls the anchors and `looks_like_ref` (`:159`) decides what counts as one; a line with no ref is prose and is dropped, so a ledger full of prose never becomes a second transcript. `summary` (`:80`) rebuilds the record from the **live transcript** — the transcript the fold never mutates — on every request, so it refreshes after each round and cannot be folded; only `Role::Assistant` non-meta text is read (:97), never a tool result (#419). `findings_message` (`:58`) returns `None` when the turn has established nothing, so no empty block is ever emitted. `append_turn_ledgers` appends it as one meta user message **beside** the read and progress ledgers, **after** the fold (`crates/jack-core/src/agent.rs:18923 @ d7c175ff5`), so no fold can elide it; module declared at `crates/jack-core/src/lib.rs:256 @ d7c175ff5`. `render` (`crates/jack-core/src/findings_ledger.rs:170`) writes the `<findings>` block: the header states it is authoritative and must be reused rather than re-read, each line is `- step N: <sentence> — refs: <path:line,…>`, and the step ruler is the same 1-based assistant-tool-round count the two other ledgers use. Bounded: `MAX_FINDINGS = 24` (`:48`), `FINDING_CHARS = 240` (`:51`), at most `MAX_REFS_PER_FINDING = 3` (`:54`) refs a line; past the cap an overflow line still states the findings existed (`:189`), so the cap never reads as "nothing was established". The `--debug` witness is `jack-fold: findings-record sid=… findings=… chars=…`. | Live loop `a_folded_request_carries_the_turns_finding_after_the_round_that_stated_it_is_evicted` (`crates/jack-core/src/agent.rs:37412 @ d7c175ff5`) drives 12 ranged reads + a write + the answer (14 requests asserted, `:37613`) through the real loop and asserts on the folded request that the stating round's body is **absent** while the finding record still carries the value and the ref; its witness is `WITNESS #407 fold=engaged finding_record=one value=kept ref=kept stated_round=evicted copies=1 folded_body=absent` (`:37785`). Unit `a_finding_renders_with_its_value_and_line_ref` (`crates/jack-core/src/findings_ledger.rs:243`): value, ref and `Current step:` all render. Unit `a_transcript_with_no_findings_has_no_block` (`:270`): no finding, no block. Unit `the_cap_truncates_with_an_overflow_line` (`:288`): past 24 the overflow line states they were established. Unit `the_render_is_deterministic` (`:318`): same transcript, byte-identical render. Unit `the_current_step_counts_assistant_tool_rounds` (`:336`): the step ruler matches the other ledgers. Unit `a_tool_result_is_never_a_finding` (`:355`): a tool result's text never becomes a finding. Unit `findings_before_the_live_ask_are_not_this_turn` (`:372`): a prior turn's conclusion is excluded. | — (no reference behaviour reproduced; Jack design) | — |

**Non-coverage / declared limits.** (1) The record captures only conclusions the turn wrote with an
explicit `path:NNN` anchor; a correct conclusion stated without an address is not recorded, because
an unanchored assertion is uncheckable and a ledger of prose is a second transcript. (2) It quotes
the turn's own words, never a tool result — a conclusion the model only ever saw inside a tool
output is not lifted into the record. (3) It is per turn: findings before the live ask are
deliberately excluded, and folding across turns stays the recall tier's job. (4) It is added only
when the fold actually engaged; below the budget nothing is elided, so there is nothing to
reconstruct. (5) It records what was concluded, not whether the conclusion is still true — a finding
the turn later revised is deduped by its rendered text, so a reworded restatement appears as its own
line rather than replacing the first.
