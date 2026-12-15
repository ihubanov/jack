# Provenance — dynmem — #314 a live store's dual-write makes the parity gate fail on its first shot

The migration verifies the new index against the flat store and refuses the switch if the two
disagree. That verification runs over a store that is still **live**: another session dual-writes a
row into the index and the JSONL at two instants, so a one-shot compare can catch the two stores
either side of a single write and read a genuine agreement as a defect.

`verify_parity` already retried for exactly that reason — but it tested
`err.starts_with("parity mismatch")`, while the recall half prefixed its own error
`recall parity mismatch for …`. `"recall parity mismatch"` does not start with `"parity mismatch"`, so
the classification fell through to "immediate failure" and **the recall half was never retried at
all**. The id-set half retried; the recall half was single-shot against a live store.

That matches the observed shape: the stale-table drop worked, and the run then failed at *recall*
parity with the store's top-5 holding rows belonging to a session writing through the migration. The
gate was right that the two stores differed; it just believed the first sample of a race.

Two further defects sat on the same path and made the failure hard to read:

- the recall error said only "mismatch", so a chunk the index did not hold was reported the same way
  as one it merely ranked elsewhere — the "missing from the index" and "misranked" distinction had no
  representation;
- the failure wrote `State::ended(..., imported, total)` and `ended` leaves `count` at `0`, so the
  marker read `count=0` beside `imported=1534` and looked like an import that had landed nothing.

The probe also compared the top `k` alone. A row entering the block mid-probe is legitimately in the
top `k` on one side and can push a shared hit past it on the other, which reads as a ranking defect
when nothing is wrong. Comparing over a window, and calling only a store hit the index cannot produce
at all `missing`, leaves the ordering comparison to misses that are real.

**Observation** (measured on the Jetson, `--exact`, one run per test):

| Gate | Result |
|---|---|
| `both_parity_mismatch_shapes_retry_and_read_failures_do_not` | pass — `recall parity mismatch` classifies as retryable |
| `a_row_appended_mid_gate_does_not_fail_the_migration` | pass — a row written throughout belongs in both stores and verifies |
| `a_failed_marker_reports_the_index_size_beside_the_import` | pass — the marker names the index size, not `0` |
| whole `jack-dynmem` lib | pass — no regression beside them |

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | Both parity mismatch shapes (id-set and recall) retry before they are believed; a store hit the index cannot produce is reported `missing`, ordering differences over a comparison window as `misrank`; and a refused marker records the index's real size beside the import count | Jet tests, `--exact`, one run each on the Jetson plus the whole crate lib: all pass. The three defects were read on this checkout — the `starts_with("parity mismatch")` test against the `recall parity mismatch` prefix, `ended` hardcoding `count: 0`, and the bare-`mismatch` error | `docs/spec/dynmem/` (migration parity gate) | — |
