# ci-watch fixtures (#477)

Recorded from the live GitLab API (project 13) on **2026-11-04**, one JSON per pipeline, via
`python3 ops/ci-watch.py --record --pipeline <id> --slug <name>`. Each file carries only the
**reduced** job shape the decision reads — `id, name, status, stage, allow_failure, created_at,
started_at, finished_at` — and nothing that carries a URL, host, runner name, user or web_url, so
the files stay safe for the `ip-publication` scan.

```json
"recorded": {"observed_at": "...", "project": 13, "endpoint": "/projects/13/pipelines/<id>/jobs?per_page=100", "note": "..."},
"pipeline": {"id": ..., "ref": ..., "sha": ..., "created_at": ..., "source": ...},
"pipeline_status_at_capture": "...",
"jobs": [ {"id": ..., "name": ..., "status": ..., "stage": ..., "allow_failure": ..., ...} ]
```

`pipeline_status_at_capture` is a **recorded fact**, not a re-resolution: pipeline ids are recorded
as they stood on the observation date. Every fixture below was captured after its pipeline had
already terminalised, so the "still running" case in `--self-test` is driven by an **explicit,
labelled override** of that recorded status — recorded fact and synthetic input are never blurred.

| fixture | ref | status at capture | what was observed |
|---|---|---|---|
| `p8501-feature-tui` | MR !1124 | `failed` | **`164366 feature-tui` failed, `allow_failure=false`**, at `12:53:59.659Z`; the pipeline did **not** terminalise `failed` until `13:10:14.267Z` — a **16m14s blind spot**. `conformance`/`tui-parity` were `skipped`; `164393 m8-evidence-staleness` was `success` with `allow_failure=true`. |
| `p8506-fmt-clippy` | MR !1127 | `failed` | **`164575 fmt-clippy` failed, `allow_failure=false`**, at `13:21:55.114Z`; pipeline still `running` at that moment, terminal `failed` at `13:37:07.030Z` — a **15m12s blind spot**. |
| `p8433-advisory-only` | main (push) | `success` | **Negative control.** The only failed job is `162000 m8-evidence-staleness` with `allow_failure=true`; the pipeline is green. An `allow_failure: true` failure must never be an early red. |
| `p8507-success` | MR !1124 (re-run) | `success` | **Negative control.** 49 jobs, **no failed job at all** — an all-green inventory emits nothing. |

No fixture captured a pipeline that was *still running* with a red blocking job; the live board had
none in the six running pipelines at capture time (8514–8519), so the strongest-witness cell is
empty and is stated rather than simulated into a fixture. The self-test covers it by overriding
`pipeline_status_at_capture` to `running`, printing that the override is synthetic.

Re-record a fixture with:

```sh
python3 ops/ci-watch.py --record --pipeline <id> --slug <name> \
  --observed-at "$(date -u +%FT%TZ)" --note "..."
```
