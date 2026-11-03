# Provenance — sage — #448 a held write is counted from the node's verdict, not the startup probe

The operator's laptop run at `main a823397e` (`build` job 156201, 2026-11-03 05:06 local) verified
the GPU split: the embedder logged `embedding tier cpu (gpu: yielded to the managed memory judge)`,
`sage-memory-judge:v16` loaded on the MX130 (965 MiB), and a real verdict landed —
`abstain 0.657 held for review: lasting-memory uncertain (p=0.66)`. Jack still logged
`committed=1 held=0` for that write. The cause was `SageMemorySink::finish_turn`: `held` was
inferred from `judge_unavailable()` (the STARTUP probe of the managed Ollama), so once the judge
loaded, every accepted submit was counted committed. The rows below are this branch's
implementation; nothing was compiled or executed on the lane's machine (the host is reserved,
#412), so CI is the only executor.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-03 | **A held write is counted from the node's own verdict.** At a verified turn end the sink snapshots the contents it is about to submit, commits them, then reads the node's operator route `GET /v1/dashboard/memory/review-queue` (`jack_sage::ReviewClient`) and matches `items[].content` to THIS turn's submitted contents. A match is `held`, not `committed`, and the row's `reason` + `p_yes` are carried as the verdict (e.g. `held for review: lasting-memory uncertain (p=0.66)`). The startup `judge_unavailable()` shortcut remains only for the all-held case. A write the queue does not list is not claimed held; a queue read failure is logged (`--debug`) and falls back to the old count, a declared gap. | The hold event and its values are the operator's note 24199 (`abstain 0.657 … (p=0.66)`); the review route and its `items[].reason`/`p_yes`/`content` fields are the pinned node's own, already implemented and wire-tested in `crates/jack-sage/src/review.rs` + `crates/jack-sage/tests/review_wire.rs`. Graded by `sage::tests::a_held_verdict_is_reported_as_held_with_its_probability` (scripted node: submit then queue) and `a_committed_write_still_reports_committed` (empty queue is the negative control). **Measured in CI only.** | `docs/spec/sage/sage-memory-gate.md` §4 | `crates/jack-cli/src/sage.rs` (unit, loopback stub) |
| 2026-11-03 | **NOT measured in this slice:** a real node's queue at the instant of a turn end (the node decides the verdict asynchronously; a row not yet stored when we read is indistinguishable from committed), and the `-p` text on a real held write. Attribution is by exact content because the queue carries no per-turn key, so an older held row with identical text would also match. The queue is the only captured verdict surface; the submit response's post-commit shape is unspecified (`sage-client.md` §3.2) and is deliberately not read. | Declared gap. | `docs/spec/sage/sage-memory-gate.md` §4 | — |
