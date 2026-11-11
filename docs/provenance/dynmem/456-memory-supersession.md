# Provenance — dynmem — memory supersession: the REPLACES gate on the write (#456)

**Established by executing running software, not by reading the reference.** The SAGE node was a
**scratch** `sage-gui` started on its own `SAGE_HOME` under `/tmp` with its own ports, driven by signed
HTTP from throwaway Ed25519 keys generated for the probe; the judge was the **real pinned
`hunch.pyz` v2.1.0** driven over its `--config` JSON-RPC against an in-process OpenAI-compatible stub
backend that forces the label distribution. Both were launched through `/tmp/jack-fleet/probe-run`, the
fleet-wide one-at-a-time interlock. No reference-CLI source file was opened (`reference.lock` policy
`behavioral-oracle`); the code claims below were read in **Jack's own** tree. **Compiled in CI only —
this host never compiles.**

The observed SAGE build **is** the held pin (`sage-version.lock` `SAGE_TAG=v11.25.4`,
`SAGE_SHA=dca0a1cd93…`), so these rows do not advance it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-11 | **Threshold on `p_yes`, never on `probability` — reading `probability` inverts the gate.** A forced-`no` REPLACES check returns `{"p_yes":0.05,"answer":"no","probability":0.95}`: `probability` is the confidence of the *answer*, not P(yes), so a gate keyed on `probability` at 0.9 would fire on a non-replacement. | Real `hunch.pyz` v2.1.0 over `--config` JSON-RPC, stub backend forcing each label; request/response pairs recorded verbatim (a1/a2). | `docs/spec/dynmem/memory-supersession.md` §2.1 | `conformance/fixtures/hunch/replaces-check-v210.txt` |
| 2026-11-11 | **`answer:null` (below the caller's `min_probability`) means keep-as-is.** At floor 0.9 a `p=0.55` check returned `answer:null` while an in-band `p=0.97` returned `"yes"`; the null is a shrug, not a "no" and not a pin/retire decision. | Same harness, the floor arm (b1/b2/b3). | `docs/spec/dynmem/memory-supersession.md` §2.2 | `conformance/fixtures/hunch/replaces-check-v210.txt` |
| 2026-11-11 | **`replaces_memory_id` is not a submit field; realised replacement is a four-call protocol.** GET old → `POST /v1/memory/submit` with an ordinary body → poll the new record to `committed` → `POST /v1/memory/{id}/challenge`, and the old record becomes `deprecated` on one strike. A body carrying `replaces_memory_id` supersedes nothing. | Signed HTTP against a scratch `sage-gui v11.25.4` at the held pin; the four calls executed end to end with the before/after record reads (F2 (a)–(d)). Corroborated by `conformance/ab/replaces/RESULTS.md:31`, where the field-based A/B realised **0/78 in both arms**. | `docs/spec/dynmem/memory-supersession.md` §4 | `conformance/fixtures/beast/sage-replaces-fourcall.txt` |
| 2026-11-11 | **The node does not hide deprecated records — the client filter is the entire guarantee.** With no `status_filter`, recall returned **both** superseded records (`total_count:2`, both `deprecated`); with `status_filter:"committed"` it returned `0`. Jack's recall requests `committed` (`crates/jack-sage/src/wire.rs:170` `OBSERVED_STATUS_FILTER`, used at `:1698`), so dropping the stale fact is Jack's constant, not the node's behaviour. | Same scratch node, the four search filters compared directly. | `docs/spec/dynmem/memory-supersession.md` §4.1, §5 | `conformance/fixtures/beast/sage-replaces-fourcall.txt` |
| 2026-11-11 | **The substitution decision is 100% Jack's — the node will not check it, and will happily deprecate the newer record.** The reverse challenge (challenging the *newer* record) also returned 200 and deprecated it, so a gate that gets the direction wrong silently loses the current fact as a lost update. | Same scratch node, the reverse-challenge arm. | `docs/spec/dynmem/memory-supersession.md` §6 | `conformance/fixtures/beast/sage-replaces-fourcall.txt` |
| 2026-11-11 | **The `--config` child accepts five check kinds and refuses the rest.** `invalid_request: check '<id>': kind must be one of yesno, pick, scale, tags, sort` for an `extract` kind. REPLACES needs none of the exotic kinds — it is a plain `yesno`. | The #457 capture, re-read here for the kind surface this page's shape sits in; real archive, no stub. | `docs/spec/dynmem/memory-supersession.md` §2.4 | `conformance/fixtures/hunch/extract-v210-not-a-kind.txt` |
