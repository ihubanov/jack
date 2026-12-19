# Provenance — sage — #618 the outbox spool lives outside `--debug` and its legacy dead-letter is migrated

**The observation.** Issue #618 was filed from #485: the outbox was created only under `--debug`, so a
session without the flag had no spool and a failed or held submit was lost, and the operator's
`~/.jack/debug/sage-outbox` still held 3 entries plus a `dead-letter/` directory.

**What the code already did.** The always-armed half was fixed by #556 (`cdd8abe49`) and #561
(`6cd6cac5a`): `outbox_from` resolves `<config-home>/sage-outbox` unconditionally (`JACK_SAGE_OUTBOX`
first), `wire.rs` sets `outbox_path` from it with no `--debug` gate, and `migrate_legacy` moves
top-level `.json` records out of `<config-home>/debug/sage-outbox` on first resolve. So the spool is
always armed at `origin/main`.

**What was left.** `migrate_legacy` filtered on the `.json` extension only, so a legacy
`dead-letter/` subdirectory — the records the drain had already given up on — stayed stranded under
`--debug`, where the live queue's `dead_letter_count` (and the `jack vitals` surface that reads it)
could not see it, and the legacy queue directory could never be removed.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-19 | Resolving the queue migrates a legacy `<config-home>/debug/sage-outbox/dead-letter/` into the live queue's `dead-letter/`, record and `.reason.txt` sidecar together, and removes the legacy tree once empty. `migrate_legacy` now delegates both moves to `move_matching`, which keeps the no-clobber rule (a name already present in the target is left alone and the source copy kept). | `crates/jack-sage/src/outbox.rs` (`migrate_legacy`, `move_matching`), graded by `outbox::tests::a_legacy_debug_dead_letter_is_migrated_into_the_live_queue` (asserts `dead_letter_count(&dir) == 1`, the sidecar content, and that both the legacy `dead-letter/` and the legacy queue dir are gone). | — | — |

No reference source tree was consulted; the inputs are the issue text, `docs/provenance/sage/561-outbox-retry-no-double-write.md`
and this crate's own tests.
