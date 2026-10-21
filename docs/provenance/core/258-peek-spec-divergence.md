# Provenance — core — #258 mid-turn peek: spec text vs shipped shape (DECLARED divergence)

The operator's `docs/AGENTIC_HARNESS_SPEC.md` is **RULED operator-verbatim** — "the operator's own
specifications and the primary source for what Jack builds" (`docs/operator-decisions.md:1000`,
status RULED). This row therefore does **not** amend the spec text. It records a divergence between
§4.7 (line 142) and the shipped implementation so the gap is owned rather than rediscovered, and
states the two resolutions, which are the **operator's** call.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **DECLARED DIVERGENCE (#258):** spec §4.7 says the mid-turn peek surfaces a while-busy prompt "truncated to 2,000 chars, once per turn". Shipped `jack-core` **truncates nothing** and dedupes **once per run**: `peek_queued_prompts` folds `prompt.text` whole, and `surfaced.insert(prompt.peek_key())` accumulates in a set that lives for the whole run (`crates/jack-core/src/agent.rs:1377-1387`), so a prompt surfaced in turn 1 is never re-surfaced in turn 3. The once-per-run shape is the deliberate #252 fix (the reference's per-turn `uuid`-only dedupe silently dropped no-uuid briefs), asserted by `a_queued_no_uuid_prompt_surfaces_once_and_is_not_lost` (`crates/jack-core/src/agent.rs:2633`), which requires **exactly once** across the run. The 2,000-char truncation has **no implementation and no test** (no `truncat` in the peek path). | Spec: `docs/AGENTIC_HARNESS_SPEC.md:142` (operator-verbatim, RULED at `docs/operator-decisions.md:1000`). Code: `crates/jack-core/src/agent.rs:1377-1387`; test `:2633`. Found verifying #252 against `origin/main` `a51f8b67`; re-confirmed on `037b36d7`. | `docs/AGENTIC_HARNESS_SPEC.md` §4.7 | `crates/jack-core/src/agent.rs` |
| 2026-10-20 | **Resolution A (doc side, operator-only):** amend §4.7 to the shipped shape — no truncation, once per run — on the operator's word. **Resolution B (code side):** implement the documented shape (truncate at 2,000 chars; re-surface per turn) — but per-turn re-surfacing contradicts the #252 acceptance (`:2633`, "exactly once"), so that test and the #252 row would have to be re-ruled in the same change. **AWAITING OPERATOR** — no ruling is recorded either way; this lane does not choose. | This row | `docs/AGENTIC_HARNESS_SPEC.md` §4.7 | — |
