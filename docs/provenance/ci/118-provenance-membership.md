# Provenance — CI — #118 provenance gate: the artifact SET, not only its bytes

`ops/provenance-build.sh --self-test` (blob `68522a39`) compared BYTES only: HEAD's rollup vs the
regenerated one. It had no arm over the artifact SET, so the two add/delete edges were unreachable
by construction — `git diff` cannot see a rollup that exists only in the regenerated tree, and
`regen` never deletes a committed one. Measured, not read: on a scratch copy of `docs/provenance`
carrying BOTH mutations (an area dir with no rollup and a rollup with no area dir) the PRE-FIX blob
printed `GREEN: regenerated rollups == committed rollups (20 area(s))` at rc=0 and finished
`SELF-TEST PASS`. The count is the tell: it is derived from `head/*.md`, so a 20-dir tree still
reports 19 when the rollup is missing.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-27 | **The provenance gate enforces MEMBERSHIP as well as drift.** `--self-test` gained a MEMBERSHIP arm (HEAD↔HEAD set equality between area-dir basenames and rollup basenames), with planted negative controls in BOTH directions. It reads the SAME tree on both sides on purpose: a rollup present only in the regenerated tree must NOT satisfy it — that is the under-publish defect (regen creates the missing rollup in the working tree and the byte diff then passes). The CONTENT arm (HEAD↔regenerated) is silent on an orphan rollup, because regen never reaches it and the working copy stays byte-identical; MEMBERSHIP is silent on drift. Neither subsumes the other, so both run. `regen()` also gained a 0-dir guard: the live arm used to print `regenerated 0 area rollup(s)` at rc=0 for a fragments-only tree (under-publish shipping silently) and the self-test red for the WRONG axis; `return 1` (not `exit`) so `set -e` aborts both call sites. The two count sites now print one `N dirs / M rollups` shape (the old live line counted dirs but labelled them `area rollup(s)`). | Executed differential on one mutant tree: pre-fix blob `GREEN … (20 area(s))` rc=0, `SELF-TEST PASS`; post-fix `MEMBERSHIP FAIL: 20 dir(s) / 20 rollup(s)`, naming `under-publish … zz-planted-under` and `over-publish … zz-planted-over`, rc=1. Clean tree: `19 dirs / 19 rollups` in both arms, `SELF-TEST PASS`, and `git status --porcelain -- docs/provenance/` empty after the live arm. Starved tree (0 dirs, 0 or 1 rollup): live rc=1 with the new refusal message in both cases. | #118; plan §6.4.1 | `ops/provenance-build.sh --self-test`; `.gitlab-ci.yml` job `provenance` |
