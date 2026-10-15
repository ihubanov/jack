# Provenance — dynmem — the embedding client + transcript vector store

**Ported from the operator's own code, not from the running reference.** The source is the staged
operator-authored `dynMem/` ( `/media/data/fun-noSync/tools/jack-port-staging/beast-sage-ts/`,
`MANIFEST.md` first). It is operator-authored throughout and **not vendor-forked**, so Jack's
clean-room discipline is not engaged; there is no reference observation to pin. The knobs and the
degradation behaviour follow the operator's **2026-10-14 ruling** (see below), which supersedes the
older #108 "fail loudly" wording for the embedding tier.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-14 | **The embedding client reads Jack's OWN knobs** `JACK_EMBED_URL` / `JACK_EMBED_MODEL` through `jack_config::env_first_set` — never a vendor-shared or tool-shared name (#153 class 2; #207 is the defect that rule prevents). There is **no baked-in endpoint**; an unset knob means "no embedding tier". Request: OpenAI-compatible `POST /v1/embeddings` `{model, input:[...]}` → `data[].embedding` (a 1536-dim `gte-Qwen2-1.5B-instruct` in the operator's deployment). | Operator ruling 2026-10-14; knobs added to `jack_config` alongside `BASE_URL_KEYS` etc. Graded by `embed::tests::*` (`config_requires_both_knobs_and_reads_jack_names` asserts the `JACK_EMBED_*` names and that a missing knob ⇒ absent; `decode_reads_data_embeddings_and_rejects_bad_shapes`). | `docs/spec/beast/sage-client.md` §2.4 (embedding dependency) | — (unit fixtures in the test module) |
| 2026-10-14 | **Fail-open, deliberately.** Absent config, unreachable endpoint, a non-2xx, a timeout, an empty response, or a count mismatch all return `None`; the tier **degrades to token-overlap scoring**, it never fails the turn. `vector::search` takes `query_vec: Option<&[f32]>` and, when `None`, ranks by the sparse BM25 signal alone — the degradation is asserted, not assumed. | Operator ruling 2026-10-14 ("absent or unreachable ⇒ fail open to token-overlap scoring, never a failed turn"). Graded by `vector::tests::search_with_no_embedding_degrades_to_token_overlap` and `embed::tests::without_live_transport_embedding_is_absent_and_fail_open`. | `docs/spec/beast/sage-client.md` §2.4 | — (unit fixtures) |
| 2026-10-14 | **The transcript vector store is embedding-agnostic.** Chunks persist as JSONL (`{id,text,vec,meta}`), load into memory, dedupe by id, and a **corrupt line is skipped, never thrown**. Search fuses the dense (cosine) ranking with the sparse (BM25) ranking by RRF; params `k0=60`, BM25 `k1=1.5`/`b=0.75`. | Ported from `vectorStore.ts` + `hybridRecall.ts`; graded against **fixture vectors** (`vector::tests::*` — open/create/dedupe, corrupt-line skip, fused search, and the BM25-only degrade). No network. | — (operator-authored port) | — (unit fixtures with fake vectors) |

**Non-coverage:** does not wire the store into the loop, does not port the vectorization driver
(`requestVirtualize`), the decisions tier, or the judge. Virtualization ships **default-off**; this
crate is the transcript tier's storage-and-ranking half and its fail-open floor.

