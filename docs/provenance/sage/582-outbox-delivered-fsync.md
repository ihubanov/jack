# Provenance — sage — outbox `delivered()` syncs the queue directory after the unlink (#582)

Security review of #561 (issue #556, the durable commit outbox) found the removal side of the
queue lacks the durability step the publish side takes. `publish_record` fsyncs the directory
after publishing (`outbox.rs:355`), but `delivered` took no `dir`, never called `sync_directory`,
and `delivered_extras` only removes the `.attempts` sidecar. A `Held` record skips the read-back
(`wire.rs:3973`), so a power loss that loses the unlink resurrects the record, the next drain
resubmits it, and there is no idempotency key — a duplicate fact. `Unconfirmed` records are
protected by their content read-back.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | A delivered record must be removed AND the queue directory synced so the unlink survives a crash: `delivered(dir, path)` now delegates to `delivered_with(dir, path, remove, sync_dir)`, which runs the directory sync **after** the unlink returned (and not at all when the removal failed). Callers in `wire.rs` (the read-back retire at `:3996` and the submit-ok retire at `:4026`) pass the queue `dir` they already hold | GREEN on `outbox::tests::delivered_syncs_the_directory_after_removing_the_record` — 17/17 `outbox::tests` and 7/7 `outbox_retry_no_double_write` passed on `jetson-agx-orin`, `rustfmt --check` clean. No RED run: the seam the ordering is asserted through (`delivered_with`) is introduced by the fix, so the test could not compile before it | `sage-ownership.md` | — |
