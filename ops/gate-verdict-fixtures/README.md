# gate-verdict fixtures (#217)

Recorded from the live GitLab API (project 13) on **2026-10-21T02:57:28Z**, one JSON per pipeline.
Each file carries what the acceptance needs to survive a moving board:

```json
"recorded": {"observed_at": "...", "project": 13, "endpoint": "...", "note": "..."},
"pipeline": {"id": 4136, "status": "success", "ref": "main", "sha": "88c525ac...", ...},
"jobs": [ {"id": ..., "name": ..., "status": ..., "allow_failure": ..., ...} ]
```

`sha`, `ref`, `pipeline_id` and `observed_at` are the identity. Do **not** re-resolve a pipeline id
to mean "the truth now": pipeline 4136 is recorded as it stood on the observation date, and that is
the fact the fixture asserts.

| fixture | ref | pipeline status | gate state of interest |
|---|---|---|---|
| p4127-failed | main | failed | both artifact gates **failed** (33104 / 33105) |
| p4136-absent | main | success | gates **ABSENT** from a 13-job inventory — the #217 green badge |
| p4158-absent | main | success | same, second instance |
| p5214-canceled-conformance | main | canceled | gates terminal **success**; conformance **canceled** (gate row ≠ tree validated) |
| p5246-passed | main | success | both gates **success** (61335 / 61336) |
| p5246-af-failed | main | success | `m8-gate-staleness` **failed, allow_failure: true** (live advisory case) |
| p5296-passed | main | canceled (observed later) | gates **success**; the pipeline terminal status is not the gate verdict |
| p5313-created | main | running | gates **created, started_at null** (queue) |
| p5299-skipped | MR | failed | gates **skipped** (rules matched, pipeline-level skip) |
| p5305-canceled-gate | MR | canceled | gates **canceled** (supersede timing) |
| p9397-main-census | main | success | **full 45-row inventory** (44 success + 1 advisory fail); all 23 release-input jobs present — the census witness for `docs/spec/ci/gate-census.md` §3, observed 2026-11-12 at `cfd83081` |

`success + allow_failure: true` has **no live instance** in the 500 newest jobs observed on
2026-10-21; `_synthetic_af_success()` in the self-test is a labelled control built from the real
`m8-gate-staleness` shape. If a live one appears, record it over the synthetic control.

Re-record a fixture with:

```sh
python3 ops/gate-verdict.py --record --pipeline <id> --slug <name> \
  --observed-at "$(date -u +%FT%TZ)" --note "..."
```
