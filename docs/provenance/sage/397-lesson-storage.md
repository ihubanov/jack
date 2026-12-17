# Provenance — sage — #397 lessons are stored in the node, and an outcome names a real memory id

**The observation.** With #369's outcome ranking wired, a lesson lived only in
`~/.jack/lessons/*.lessons.jsonl` under a positional label (`l0`, `l3`). The outcome report
therefore had no SAGE memory id to name, so the node could not rank a lesson by its own outcome
record. The lesson namespace itself is already fixed by `docs/spec/dynmem/reasoning-agent.md` §6.2:
`jack-lessons/<project>/<role>/<domain>`, deliberately outside the memory gate's facts domain.

**The wire shapes, read off a live stub node.** The `#397` lesson test records every request the
client sends and prints them on failure. One audited lesson write plus an outcome report emit,
in order:

| method | path | body |
|---|---|---|
| POST | `/v1/memory/submit` | `{"confidence_score":0.8,"content":"<record json>","domain_tag":"jack.lessons.…","embedding":null,"memory_type":"fact","provider":"test"}` |
| POST | `/v1/embed` | `{"text":"<record json>"}` |
| POST | `/v1/memory/hybrid` | `{"domain_tag":"","embedding":[0.1,0.2,0.3],"embedding_provider":"…","min_confidence":0.0,"provider":"test","query":"<record json>","status_filter":"committed","top_k":5}` |
| POST | `/v1/memory/mem-1/outcome` | `{"outcome":"helped"}` |

Two things the observation fixes that a guess gets wrong:

* the memory id a lesson **writes** comes back in the **submit body** (`memory_id`), while the id
  an outcome report **names** rides the **path** (`/v1/memory/{id}/outcome`), not the body. The
  first version of the test asserted the id in the body and failed on the real request.
* a write is **not** confirmed by the submit's 2xx alone: the audited submit runs a read-back
  (`POST /v1/embed` + a recall lane) and refuses with "the write was NOT confirmed" when no query
  completes. A stub that answers only the submit reports every write as unconfirmed.

The list route (`GET /v1/memory/list?domain=…&limit=…&sort=newest`) is read from the design note
(spec `sage-client.md` §7), not from a live node here; the stub test does not exercise it.

**The shape.** `crates/jack-cli/src/lesson_store.rs` is the node-backed `LessonStorage`:
`NodeLessonStore` writes one lesson memory per lesson (keeping the node's `memory_id` as the
lesson id), one generation memory, one pointer memory as the single commit point, and
last-write-wins trial/status memories folded on read. The `LessonFileStore` stays as the offline
fallback and mirror, so a session with no live node (or whose node stops answering) reads exactly
what it did before. `open_lesson_store` returns the file store alone when there is no node, which
keeps the "no store call when the gate is off" contract by construction. Both drivers (`-p`'s
`turn::prepare` and the interactive host) build the store the same way.

**Graded by.** `crates/jack-sage/src/wire.rs`
`egress_tests::a_lesson_memory_id_from_the_node_takes_an_outcome_report` — a stub node mints
`mem-1` on submit, answers the read-back embed and query, and the test asserts the outcome report
names the id in the path. `crates/jack-cli/src/lesson_store.rs` tests cover the generation
round-trip with node ids, last-write-wins trial/status folding, one-time migration from the file
store, the file-store fallback when there is no node, and a node-minted lesson id taking an
outcome report.
