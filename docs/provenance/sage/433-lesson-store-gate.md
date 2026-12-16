# Provenance — sage — #433 the lesson store is not opened when the reasoning gate is off

The finding was read off the tree, not guessed: `turn::reasoning_window`
(`crates/jack-cli/src/turn.rs`) built the lesson store BEFORE `settings.is_on()` was consulted.
`open_lesson_store` (`crates/jack-cli/src/lesson_store.rs`) wrapped any live node in a
`NodeLessonStore` and immediately ran `migrate_from_file`, which reads the node's pointer and
uploads every local `lessons.jsonl` generation as a SAGE memory. So a session with the reasoning
gate OFF still made SAGE lesson requests and pushed local lessons to the node.

The fix answers the gate before the node is touched:

* `open_lesson_store` takes `gate_on: bool` and returns the plain `LessonFileStore` alone when it
  is false — no `NodeLessonStore`, no `migrate_from_file`, no node read or write.
* `reasoning_window` does not even resolve a node when `settings.is_on()` is false (`lesson_node_for`
  / `live_session_lesson_node` are not called), and passes the same answer to `open_lesson_store`.

The test is measured against a `RecordingNode` that records every `write_memory`/`list_memories`
request: with the gate OFF and a local file store that holds a generation AND a pointer (the exact
shape the migration uploads), `open_lesson_store` makes ZERO node requests and the returned store
reads the generation from the file store. A companion gate-ON arm on the same fixture proves the
recording node WOULD see a write, so the zero-request assertion is not vacuous.

| Date | Behaviour | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-17 | With `ReasoningSettings::is_on()` false, `open_lesson_store` returns the file store alone and makes zero node requests even when local lessons and a pointer are present to migrate | `crates/jack-cli/src/lesson_store.rs` `a_gate_off_open_makes_no_node_request`; companion `a_gate_on_open_migrates_and_requests_the_node` proves the same node setup records a write when the gate is on | — | `RecordingNode` |
| 2026-12-17 | `turn::reasoning_window` does not resolve the session's lesson node when the gate is off | code read at `crates/jack-cli/src/turn.rs` (`reasoning_window`) | — | — |

**Graded by.** `crates/jack-cli/src/lesson_store.rs` tests `a_gate_off_open_makes_no_node_request`
and `a_gate_on_open_migrates_and_requests_the_node` (the pair — zero when off, non-empty when on).
