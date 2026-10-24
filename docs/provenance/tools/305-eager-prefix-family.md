# #305 — an eager prefix family is surfaced, not dropped

**The observation.** Pipeline `6313` at `47d5dbb5`, jobs `88139` (`test`), `88143`
(`feature-webfetch`) and `88144` (`feature-grep-tool`): the same three
`jack_tools::deferred::tests::*` rows failed in all three — `eager_prefix_keeps_a_family_surfaced`
(`left` side of `sel.is_loaded("sage_recall")` false), `load_clamps_to_the_hard_maximum`
(`left: 0, right: 25`) and `shortlist_caps_at_twelve_and_collapses_duplicate_installs`
(`left: 0, right: 2`). The other 99 (`test`) / 105 (feature rows) passed, including
`relevance_preloads_the_matching_tool` and `load_returns_matches_best_first`, so the ranking
path itself was working.

**Mechanism 1 — a real defect: dropping is not surfacing.** `DeferredState::new` filtered every
`policy.is_eager(&t.name)` entry out of the pool, then seeded `loaded` from `policy.eager` alone.
`is_eager` also answers true for the `eager_prefixes` family (`sage_`), and no member of that
family is in `policy.eager`, so each member was removed from the stub catalogue *and* was not in
the loaded set: the family became invisible — neither surfaced nor stubbed. `new` now inserts
each filtered eager name into `loaded` as it removes it from the pool.

**Mechanism 2 — two fixtures measured a different rule.** `TokenOverlap::rank` deliberately skips
any query token carried by more than four fifths of the pool (the rule behind
`token_overlap_skips_a_token_shared_by_the_whole_pool`). The clamp fixture named all 40 entries
`pdf_tool_{i}` with the summary "pdf helper" and asked for `"pdf"`, so `pdf` was carried by
40/40 and earned nothing: 0 matches, and the `0` is the tell that the clamp never ran. The
collapse fixture had 20 `pdf_merge` installs against a single `pdf_split`, so `merge` sat at
20/21 and was skipped the same way. Both fixtures now split the pool so each query token is
carried by a minority: `pdf_alpha_*` / `pdf_beta_*` with the query `alpha beta`, and
`pdf merge split` against 20 merge + 8 split installs. The clamp and the collapse are then
measured, rather than the dominance rule being measured twice.

**Why the assertion is the specification.** The three rows were written before the code that
satisfies them; the failure of the first exposed a defect in `new`, and the failure of the other
two exposed fixtures that could not reach the code under test. No assertion was weakened: the
counts (`25`, `2`) and the surfacing claim are unchanged.
