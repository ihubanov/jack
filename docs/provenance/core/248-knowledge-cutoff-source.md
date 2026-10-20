# Provenance — core — #248 the §2.11 knowledge-cutoff sentence now has a configured source

**Provenance class: `observed` (of Jack's own binary) over an `operator-specified` section (§2.11 is
the operator's document).** Follow-up to [`248-knowledge-cutoff-limit.md`](248-knowledge-cutoff-limit.md),
which recorded the divergence at a point in time. This fragment records the remedy and supersedes that
row's *"no production path ever populates that fact"* **as a statement of current behavior**; the
earlier row is retained unedited as dated evidence (fixture rule).

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **The §2.11 `{{MODEL_INFO}}` knowledge-cutoff sentence is now conditionally reachable from the binary.** `build_facts` no longer hard-codes an empty cutoff: it calls a new `knowledge_cutoff(layers, model)` (`crates/jack-cli/src/session_facts.rs:210`; function at `:160–166`) that resolves a value through Jack's usual precedence chain — **(1)** `JACK_KNOWLEDGE_CUTOFF` (direct, `:41`), else **(2)** the `knowledge_cutoffs` setting, a **model→cutoff map** looked up by the resolved model id (`:164`). When a value is supplied, the renderer (`crates/jack-core/src/prompt.rs:574–593`, clause at `:587–592`) emits the sentence; a model the map does not name leaves the fact **empty**, so the sentence is correctly absent. No default, no fabricated date table. | `knowledge_cutoff` in `crates/jack-cli/src/session_facts.rs:160–166`; call site `:210`; `knowledge_cutoffs` setting lookup `:164`; renderer unchanged in `crates/jack-core/src/prompt.rs:587–592`. | `docs/HARNESS_AGENT_PROMPTS.md` §2.11 | none — §2.11 is `operator-specified`; there is no reference capture to cite |

**A source, not a default.** The remedy supplies a *source* (option **(a)** of the earlier row) without
choosing a date for a model Jack cannot observe: an unnamed model resolves to empty and the sentence is
honestly absent. Authored in MR **!475** (branch `jack-core/248-knowledge-cutoff` @ `b23d4d4c`); the
line citations above pin that commit. **Landed:** !475 merged 2026-10-20 (merge commit `579aefd8`,
on `main`); the citations above were re-verified against `main` at that merge — `knowledge_cutoff`
at `session_facts.rs:160`, call site `:210`, `knowledge_cutoffs` lookup `:164`, renderer clause
`prompt.rs:587–592`. The source is now reachable from the shipped binary.
