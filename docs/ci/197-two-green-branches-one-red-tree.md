# #197 (harder half) — two green branches, one red tree. A PROPOSAL, not an implementation.

**The failure, stated exactly.** !305 was green on its own pipeline (3927, `msrv-floor` included) and
red on the merged tree (main, 3943). Neither branch's own evidence was wrong. A green MR pipeline tests
`branch ∪ base`, and the base keeps moving, so it cannot see the merge of two *peers*. That half is what
`auto_cancel_pending_pipelines: disabled` did **not** fix.

## The measured constraint (operator, 2026-10-14) — it is VOLUME, not concurrency

| measured now | value | what it corrects |
|---|---|---|
| jobs running concurrently | **34** | the runner is **not** short of parallelism (your earlier assumption, corrected) |
| jobs pending | **100+** | the queue is the bottleneck |
| open MRs | **12** | each pipeline ≈ **25–40 jobs** |
| main pipelines outstanding at once | **3** (3943 running, 3963 + 3976 pending) | **two merges landed on a commit whose own pipeline had not finished — #197, live** |
| your diagnostic jobs | queued **>30 min** | behind that volume |

`auto_cancel_pending_pipelines` is **disabled project-wide**, which was the right call for **main** (a
main commit must keep its pipeline) and the wrong one for **MR refs**, where a superseded pipeline is
pure waste. You are cancelling MR pipelines by hand (3960, 3956); that does not scale.

## Recommendation, first — `workflow:auto_cancel:on_new_commit` (one place, MR-only) — **removes runs**

**Version support: verified on this instance.** A `POST /ci/lint` of a config carrying
`workflow: auto_cancel: on_new_commit: interruptible` returns **`valid: true`, no errors, no warnings**
(GitLab **CE 18.9.2**).

Set it **per workflow rule**, so the asymmetry is expressed where the pipeline source is known:

```yaml
workflow:
  auto_cancel:
    on_new_commit: interruptible          # 'conservative' = only cancel if the running job is interruptible
  rules:
    - if: $CI_PIPELINE_SOURCE == "merge_request_event"   # MR refs: superseded runs DIE
    - if: $CI_COMMIT_BRANCH                               # main: keep one pipeline per commit
```

**`interruptible` must be set on the jobs for it to bite.** It is `true` by default (the repo already
sets it in `default:`), and the few jobs that must NOT be interrupted — `publish` (a half-cancel
half-publishes a tag) and `arm-mrs` (it arms/merges other MRs) — already carry `interruptible: false`,
which is exactly the set that should survive. `on_new_commit: conservative` would let those finish;
`interruptible` cancels every interruptible job immediately. **Recommendation: `interruptible`.**

**Update 2026-10-20 (#156/#154): the must-survive set grew by one chain.** `sage-node` → `build` →
{`surface-coverage-gate`, `vendor-voice-gate`} now also carry `interruptible: false`. The evidence: on
main the ~9-minute `build` lost the cancel race to the next push on **every** release-inputs merge, and
the gates (which `needs: [build]`) were created and canceled with it — never executed, so never a
verdict. Scope is unchanged: those jobs are created only when `.release-inputs` matches, so a docs-only
push still cancels freely. The cost is honest and wider than main: `*release-inputs` creates the chain
on MR pipelines too, and a superseded MR push now leaves its build running. That cost buys the first
gate verdicts ever produced — before this, the scan showed **0 success, 0 failed, 4 canceled**, on MR
and main refs alike, because a crate-touching pipeline of either kind loses its gates to the next push.

**Cost: NEGATIVE runner minutes.** It removes the ~2× superseded-MR-pipeline factor, which is most of
the 100+ pending queue. This is the cheapest win available and it does not change the main-ref shape.

## Recommendation, second — the merge gate + serialised window — **≈ 0 extra minutes**

1. **`only_allow_merge_if_pipeline_succeeds = true`** (currently **`false`** — why a red MR can land).
2. **One MWPS at a time; the next armed only when MAIN is green** — the thing a merge train gives and CE
   does not — driven by the existing `arm-mrs`.
3. **A red main freezes arming.**

## The option that is unavailable — and its cost, for the record

**This instance is GitLab CE 18.9.2** (`/version` → `enterprise:false`; project `license: n/a`;
`merge_pipelines_enabled` unset). **Merged-results pipelines and merge trains are Premium-only:
unavailable.** They **add** runs (a whole pipeline per MR against `branch ∪ current main`: `build` ≈ 9
min, pipeline ≈ 25–40 jobs) — ~**twelve more heavy stages** against a queue already 100+ deep. The
worst possible lever on this runner, and moot on CE.

## What happens to the OTHER open MRs when main goes red — today vs proposed

- **Today**: they keep merging, judged only on their own green branch pipelines, landing **on top of a
  red main** — three outstanding main pipelines right now is that failure, live.
- **Proposed**: a red main **freezes arming**. Peers are **not re-run** (no runner cost) and **not
  blocked on their own merit** — they **queue** until main is green, then land one at a time.

## If this is implemented (not by me) — two hard requirements

- It touches `.gitlab-ci.yml`, so it must pass **`conformance/gates/ci-needs-coherence/check.py`**
  before anyone pushes it: a `workflow:` change is exactly the kind that can make every pipeline
  **uncreatable** (#204) rather than merely red.
- `workflow:` is evaluated before any job — a syntax error there creates zero pipelines everywhere, so
  it must be lint-verified (`POST /ci/lint`, as above) **and** `ci-needs-coherence`-checked first.

## AWAITING OPERATOR (I have changed nothing)

- The `workflow:` change, the `only_allow_merge_if_pipeline_succeeds` flip, and the home for the
  serialisation guard are all **yours** (project setting / `.gitlab-ci.yml`).
- If you prefer the CE-compatible **pre-merge** variant (an authored job that merges `origin/main` into
  the branch and runs the touched gates), say so — that one is real runner minutes, not negative.
