# Provenance — core — `operator_origin` is a leading-prefix match (#702 row 5)

Security's review on #702 found that `is_harness_block` recognised a harness block only by its
LEADING bytes (after `trim_start`), so a non-meta block opening with ordinary prose and carrying a
harness marker later in the text was recorded as the operator's own turn — setting
`operator_origin == true`, the `#656` authorship flag that unlocks the `#575` own-session latch
exemption. The defect is in Jack's own authorship predicate; no reference behaviour is claimed.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-21 | **R5 (MEDIUM): authorship is a property of the whole block, not its opening bytes.** `is_harness_block` returned `text.trim_start().starts_with(marker)` over `HARNESS_MARKERS`; `operator_origin = (0..content.len()).all(|block| !is_harness_block(…))` at the `#656` site and the replay's `UiEvent::MetaTurn`/`UserTurn` pick both read that. It now scans the block per LINE (`text_carries_harness_marker`): any line whose trimmed start opens with a marker makes the block the harness's, so a prose-first block with a folded unit further down is never operator-origin, and a marker-opening block is never operator-origin even with `is_meta: false`. `HARNESS_MARKERS` itself is untouched (row 1's shared constant). | `crates/jack-core/src/agent.rs` (`is_harness_block`, `text_carries_harness_marker`); test `agent::tests::a_marker_later_in_a_block_denies_operator_origin` — asserts a prose-first + `[background subagent …]`-later non-meta block is harness text and records `operator_origin == false`, a marker-opening non-meta block is never operator-origin, and the positive control (unmarked multi-line prose) stays the operator's. RED on `97281bcfd`: `a harness marker on a later line makes the block the harness's` (2 failed, exit 101). GREEN: `test result: ok. 2 passed; 0 failed`; `jack-core` lib `test result: ok. 2047 passed; 0 failed`. | `docs/spec/perm/permission-model.md` | `crates/jack-core/src/agent.rs` |
