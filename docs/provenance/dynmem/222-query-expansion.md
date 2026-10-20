# Provenance — dynmem — query expansion (#222)

**Ported from the operator's own code, not from the running reference.** Query expansion is the
operator-authored `requestVirtualize.ts` + `virtualizeWiring.ts` half of claude-local's `dynmem/`
tier (operator-authored, not vendor-forked), so Jack's clean-room discipline is not engaged; there is
no reference observation to pin. It depends on the active-thread tier (#221, `221-active-thread-tier.md`):
expansion reuses the pins that tier already computed, and adds no model call of its own.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **Transcript recall is anchored on the resolved thread, not just the literal cue.** `recall_for_request_anchored(cue, anchors, deps, opts)` searches the transcript tier once per query — the live cue first, then each anchor (a pinned objective), deduped — and **unions** the per-query hits best-first, de-duped by id, so the cue's own ranking leads and an anchor may only **add** a hit. **Strictly additive**: an empty anchor set (or `expansion` off) is byte-identical to `recall_for_request`; decisions recall stays on the live cue, so an ambiguous cue ("do that too") recalls the pinned ask's slices without perturbing the decision tier. | Ported from the operator's `BEAST_SAGE_QEXPAND`; graded by `virtualize::tests::query_expansion_adds_a_pin_hit_the_live_cue_misses` (the pin's slice is unreachable from the cue alone), `virtualize::tests::query_expansion_dedupes_by_id_across_queries`, `virtualize::tests::query_expansion_off_is_the_plain_cue`, and `virtualize::tests::query_expansion_leaves_decisions_on_the_live_cue`. | — (operator-authored port) | — (unit fixtures) |
| 2026-10-20 | **The switch is Jack's own name, default ON.** `JACK_DYN_MEM_QEXPAND` (the counterpart of the operator's `BEAST_SAGE_QEXPAND`, #153 class 2): absent/empty enables expansion, only an explicit falsy value (`0`/`false`/`no`/`off`) opts out. The env chain is `JACK_`-only, asserted by `jack_config::tests::env_key_chains_are_jack_only`. | Ported from the operator's default-ON `BEAST_SAGE_QEXPAND`; graded by `virtualize::tests::qexpand_switch_is_default_on_and_opts_out_on_a_falsy_value`. | — | — (unit fixtures) |
| 2026-10-20 | **The caller passes the tier's pins as anchors.** `Agent::request_messages` reads the live pins from the armed `ThreadState` (`pins()`) and hands their text to the anchored recall, so the resolved objective — not the folded-out cue — drives the extra searches. | Issue #222 contract ("reuses the pins that #221 already computed"); graded by `agent::tests::request_messages_anchors_recall_on_the_resolved_pins` — the acceptance artifact, asserted at the CHILD seam (a store that answers only the pinned objective's text still contributes a hit to the folded attachment for an ambiguous cue). | — | — (loop + unit fixtures) |

**Scope of this slice.** The transcript tier is now searched once per query (cue + pins) and unioned;
decisions remain cue-only, so the feature can only **add** recall. No extra model call is made — the
anchors are the pins #221 already computed.
