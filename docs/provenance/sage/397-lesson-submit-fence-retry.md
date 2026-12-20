# Provenance — sage — #397 a fenced or id-less lesson submit no longer aborts the migration

**The observation.** Lessons exist on the node, but the migration aborted before its generation
pointer was written, so every lane stayed on `no-live-lessons` (155 of 155). Two node answers that
are *not* refusals did it, both read off the code path and then off a stub node:

* **503 fenced** — the node held the signing key. The submit grades `Held` (see
  `crates/jack-sage/src/submit_class.rs`: the fence body names `held`/`temporarily`/`fenced`/
  `awaiting proof`), so an identical retry is safe. `write_domain_memory` passed an **empty**
  retry schedule, so the first fence was a hard `Rejected`, `migrate_from_file` returned early and
  no generation pointer was written.
* **202 `status:"indeterminate"`** — the node accepted the write and has not returned a
  `memory_id` yet. The write path treated a missing `memory_id` as `Malformed`, so the same abort
  happened on a write the node had *taken*.

**The fix.** `write_domain_memory` now waits on the ordinary held-retry schedule
(`held_schedule()`, the same `HELD_RETRY_BACKOFF_SECS`/`HELD_RETRY_JITTER_MS` the rest of the write
path uses), and when the accepted body carries no `memory_id` the id is resolved by reading the
lesson domain back (`lesson_id_by_readback`, four bounded waits totalling ~5 s) and taking the
newest row whose content is this record. Only a read-back that never finds the record is an error,
and it says so. The read-back asks the same re-homed domain the write used, so the two cannot
disagree.

**Graded by.** `crates/jack-sage/src/wire.rs`
`egress_tests::a_fenced_then_empty_lesson_submit_still_yields_the_node_id` — a stub node answers
the first submit `503` with the fence body, the second `202 {"status":"indeterminate"}`, and the
list route with the record; the test asserts the returned id is the list row's and that exactly
two submits left the client.

One timing fact the stub had to encode: the held retry's own sleep is ~2 s, so a stub with an idle
timeout closes the socket before the retry arrives and the retry is `Connection refused`. The stub
therefore serves until the test sets a done flag, rather than timing out.

**Proofs.** On `jetson-agx-orin`, branch files, one-at-a-time: `cargo test -p jack-sage --lib
lesson` → `9 passed; 0 failed; 363 filtered out`; `cargo test -p jack-cli --features
live-transport --bin jack lesson_store` → `8 passed; 0 failed; 1110 filtered out`. Nothing here
cites a reference tree.
