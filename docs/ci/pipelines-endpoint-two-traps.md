# The pipelines endpoint: two traps that both read as "there is no pipeline"

Measured **2026-10-23**, project 13, GitLab CE **18.9.2**, during the !629 landing. Both traps produce
a plausible-but-false reading. Neither returns an error, so both are silent.

## Trap 1 — `?sha=` is an EXACT match; an abbreviated sha returns `[]`

| query | response |
|---|---|
| `GET /projects/13/pipelines?sha=cce8d3e1` (8 chars) | **`[]`** |
| `GET /projects/13/pipelines?sha=cce8d3e1e5678e7b901e1885db1fa9ff96c40e3a` | **2 rows**: `5921` `merge_request_event` ref `refs/merge-requests/629/head`; `5919` `push` ref `spec/m8-contract-changes-scope` |

An empty result is textually indistinguishable from "this sha has no pipeline", which is a real and
separate phenomenon (see `#197-serialisation-guard.md`: once an MR is open, the push pipeline is
suppressed by `$CI_OPEN_MERGE_REQUESTS → when: never`). Conflating the two turns a filter miss into a
`NEVER_RAN` verdict, or into a false claim that the workflow rule fired.

Two independent witnesses the same day: the first row above, and jack-architect hitting the same `[]`
twice before passing the full sha.

**How to apply.** Always pass all 40 characters, or fetch `/pipelines` and filter on `sha` client-side.
A "no pipeline at this sha" claim must state which of the two it measured, and must show a 40-char query.

## Trap 2 — `before_sha` is all-zero on a rebased branch push, so the `changes:` base is ABSENT

`changes:` is evaluated against a base commit, and on a push pipeline that base is `before_sha`. On a
branch push created by a force-push (the usual shape after a rebase) the field comes back as forty
zeros: the diff cannot be computed, so **every** path rule matches and the pipeline carries the full
release-input set — even for a one-file docs change.

Measured over every branch push pipeline in the recent window:

| before_sha | pipelines | jobs created |
|---|---|---|
| `00000000…` | 8 (`5888`, `5891`, `5894`, `5896`, `5899`, `5904`, `5909`, `5919`) | **52** (all eight) |
| real sha | 4 (`5916`, `5917`, `5912`, `5882`) | **9 / 11 / 24 / 29** |
| real sha, on `main` | `5922` at `018dca94`, before `d8c6f3a0` (the !629 merge, a one-file docs diff) | **15** — the shipping chain is path-filtered, not automatic |

**Same sha, different census.** At `cce8d3e1` two pipelines ran: `5921` (MR, cumulative diff vs
merge-base = one file) created **11 jobs** with no release gate in the set; `5919` (push, zeroed base =
all files) created **52 jobs**, including `licence-coherence` 77094 and both `m8-evidence-*` jobs.
Identical tree, different job set, because the two pipelines evaluate `changes:` against different
bases. **A job census is not a property of a sha** — always name the pipeline object beside it.

So: do not read 52 jobs as "this push touched `.release-inputs`" (it may have touched one docs file),
and do not read a push pipeline's job set as "the increment" (there is no increment when the base is
zeroed). Read the base first.

**Method for the count, so it can rot visibly:** pipeline list `?per_page=60` on 2026-10-23, every row
with `source=push` and a non-`main` ref; job count = length of `/pipelines/<id>/jobs?per_page=100`; base
= `before_sha` from the single-pipeline GET (the list endpoint reports it as `null`). Window-bounded:
re-measure before citing the ratio.

*Limit of this row:* the 12/12 correlation and the two pipeline objects above are measured; the link
"zeroed base ⇒ all-true" is the documented all-zero-`before_sha` behaviour and is consistent with the
census, but it has not been isolated here with a controlled force-push on a fixed diff.

## Companion — who gates the merge

`MWPS` keys on the MR's **`head_pipeline`**, not on every pipeline at the sha. On 2026-10-23 !629
merged at 00:56:49.563Z (`018dca94`) with its head pipeline `5921` green at 00:56:48.444Z while the
sibling push pipeline `5919` still had eleven `af=false` build jobs in flight and terminaled `failed`
at 01:00:11.289Z. A base is certified by the **main push pipeline created at the merge commit**, never
by the MR pipeline or by the pre-merge branch push — and certified by the **job name**, not by the set
size: `5922` carries only 15 jobs, because a one-file docs merge matches no shipping rule. "The main
pipeline is green" says nothing about a job that main's path filter did not create.

`5922`'s own `77185 gate-verdict` shows both halves at once. The pipeline created **neither**
`m8-evidence-*` job, and the verdicts it prints come from another pipeline entirely — **stated sha
`018dca94`** (`5922`, the `main` push) vs **read sha `d8c6f3a0`** (pipeline `5918`, whose `77087`
`surface-coverage-gate` and `77088` `vendor-voice-gate` jobs actually ran), with the coverage line
naming both: `coverage: 1 changed path(s) between d8c6f3a0..018dca94; none touch a release input — the
verdict still covers the tip`. Name both objects whenever a verdict and a tree are separated this way.

## Re-measured 2026-10-24 — three `main` pushes in one hour, three job sets

Same project and version, read by endpoint at 06:52Z. Job count = length of
`/pipelines/<id>/jobs?per_page=100`; changed paths = `/repository/commits/<sha>/diff`; base =
`before_sha` from the single-pipeline GET.

| pipeline | ref / sha | `before_sha` | changed paths (count — endpoints) | rows | stage histogram |
|---|---|---|---|---|---|
| `6278` | `main` `2031c4df` | `b17d4044` | 3 — `docs/provenance/core.md`, `docs/provenance/core/253-teams-ended.md`, `docs/spec/session/resume.md` | **18** | lint 13, test 3, conformance 1, `.post` 1 |
| `6282` | `main` `f239b6f5` | `2031c4df` | 8 — six under `crates/`, plus `docs/provenance/tui.md`, `docs/provenance/tui/295-u2-live-status.md` | **42** | lint 14, **build 19**, test 6, conformance 2, `.post` 1 |
| `6283` | `main` `ed8dee46` | `f239b6f5` | 1 — `conformance/fixtures/tui/capture-160x40/README.md` | **16** | lint 10, test 3, conformance 2, `.post` 1 |

Two docs-only merges 30 minutes apart produced **18 and 16** rows, not one "docs shape". The name-set
delta `6278 → 6283` is exactly four jobs: `+tui-parity`, `−provenance`, `−ip-provenance`,
`−ip-provenance-report`. Each follows from that job's `changes:` list at `ed8dee46` — `tui-parity`
names `conformance/fixtures/tui/capture-160x40/**/*`, the provenance trio names `docs/provenance/**/*`
(plus the IP gate's own directory). `crates/**` is a `.release-inputs` member, so `6282` alone carries
the build stage — a README under `conformance/fixtures/tui/` is not a release input. Cite the pair
(count, stage histogram) beside the pipeline object, never the count alone.

**Same tree, two censuses.** `259887a0` ran twice in the same window: branch push `6279`
(`before_sha=00000000…`) created **55** rows (lint 23, build 19, test 10, conformance 3) while MR
pipeline `6280` at the identical sha created **12** (lint 9, test 1, conformance 2). That is a sharper
pair than trap 2's 52/11: on the branch push the zeroed base matches every `changes:` rule (trap 2's
behaviour), the MR pipeline is its own narrower set, and neither carries a `.post gate-verdict` — that
row exists only on default-branch pushes (`stage: .post`, `interruptible: false`, `when: always`). It
therefore starts when the regular stages clear and terminals **last**: on a main push `conformance`
finishes before `gate-verdict`, and the pipeline is not terminal until `gate-verdict` has a
`finished_at`. `6283` shows the ordering as rows: the last regular job is `87311 tui-parity`
`fin=06:55:11.375Z`, then `87312 gate-verdict` runs `st=06:55:13.056Z fin=06:55:43.164Z`, and the
pipeline terminals at `06:55:43.279Z` — 1.3 s after its `.post` row.

**Two terminal-row reads from the same window**, offered as fields only. `87163` — `msrv-floor | test |
success | af=False | st=2026-10-24T06:18:53.630Z fin=2026-10-24T06:27:27.950Z` on `6278` at
`2031c4df`; it witnesses the floor job at that tree, nothing wider. And `6279` terminaled `success` at
`06:46:19.548Z` even though its branch was deleted by `!695`'s merge at `06:42:41.997Z`: its last job
`started_at` is `06:39:16.407Z`, so no job started inside the delete→recreate window and the race did
not bite. A green at a deleted ref is not automatically void — classify from a fatal line, and here
there is none. (The race itself is real; see `197-artifact-chain-cancel.md`.)

*Window-bounded like the trap rows above: re-measure before citing a count.*
