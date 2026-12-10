# 921 — a skipped branch pipeline is not a twin

## Observation

The twin-pipeline-live gate REDed on a commit whose branch pipeline was `skipped` (`ci.skip`, no
jobs run) and which also had its MR pipeline. `find_twins` took any non-default-branch row as the
branch half of a pair and never asked whether it had run anything, so a push that deliberately
skipped CI was still counted as a second payment for the commit.

The fix is at the pairing predicate, not at the reporting: a skipped branch row is dropped from the
pair, and `is_skipped` is defined on `status` because that is what `ci.skip` collapses the pipeline
to. A sha with only a skipped branch row and an MR is not a twin; if the same sha also carried a
branch pipeline that really ran, `live` still pairs and it REDs.

The exclusion is narrow on purpose. The alternative — treating any pair as a twin whenever the MR
exists — would keep the false RED, and treating `skipped` as a general not-a-twin arm without the
`live` re-check would lose a genuine twin that happened to be published beside a skipped push to
the same sha. The self-test now pins both directions.

The recorded fixtures still hold: all four documented pairs (`p7250/p7251` included) are
`failed`/`canceled`/`success`, none skipped, so the twin fixture still REDs at exactly 4 pairs and
the clean fixture still carries zero.

## Evidence

| Date | What was observed | Where | Files | How verified |
|---|---|---|---|---|
| 2026-12-10 | `find_twins` accepted any branch row as the branch half, so a `ci.skip` push (status `skipped`, no jobs) paired with its MR and REDed the gate | the pairing loop in `find_twins`, `ops/twin-pipeline-gate.py` | | read of `find_twins` before the change; the reproducer is the new PASS arm |
| 2026-12-10 | `is_skipped` is defined on `status == "skipped"` — the collapsed form `ci.skip` produces, and the only field the window carries that distinguishes a no-job pipeline | `is_skipped`, `ops/twin-pipeline-gate.py` | | the two new arms exercise both the skipped row and a skipped+live mix |
| 2026-12-10 | A sha with a skipped row AND a live branch row still REDs: `live` filters only the skipped row, so the remaining one pairs | `find_twins`, `ops/twin-pipeline-gate.py` | | `a skipped branch + a RUN branch + its MR is still a twin` → exit 1 |
| 2026-12-10 | The four recorded twin pairs are none of them skipped, so the exclusion cannot silently empty the real fixture | `ops/twin-pipeline-fixtures/twin-window.json` statuses | | `twin fixture carries exactly 4 pairs` still ok |
| 2026-12-10 | Full `--self-test` green with the change, including every existing not-a-twin arm and the positive control | | | Jetson run via `one-at-a-time`, `SELFTEST rc=0` |
