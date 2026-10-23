# #197, the artifact half — measured a second time: the auto-cancel and the manual supersede are DIFFERENT agents

**The issue's sentence.** "A merge that touches a build input can have its `build` cancelled by the next
merge, and if that next merge touches no build input, `main` ends up green with NO artifact for the code
that just landed."

**What the 2026-10-23 instance shows.** The first clause no longer holds for the protected chain: the
`interruptible: false` set (`sage-node` → `build` → gates, #156/#154) **absorbed** the docs-only push and
kept running. The harm still landed — `main` is green at `61468dc2` with no artifact for the
release-input merge `c349bf84` — but through a **manual pipeline cancel**, not the docs-only merge.

The lesson is the partition, not the anecdote: **`interruptible: false` protects a job from
new-commit auto-cancel. It does not protect it from a manual pipeline cancel.** Those are two
different operators on two different scopes, and only one of them is configurable.

## The sequence (UTC, 2026-10-23; every row read from the jobs endpoint)

| time | event | evidence |
|---|---|---|
| 07:19:09.548 | `!646` merges — `ci(#161): wire the plugin-confinement gate`; changed `.gitlab-ci.yml` + `conformance/gates/gate-wiring/manual-only.txt` | `GET /merge_requests/646/changes` |
| 07:19:13.015 | **p6008** created, `main` @ `c349bf84` (the `!646` merge commit). `.gitlab-ci.yml` is a member of the `.release-inputs` anchor's `changes:` array (`.gitlab-ci.yml:1160` @ `c349bf84`; the anchor is `.release-inputs: &release-inputs` at `:1156` — there is no `.release-inputs` *file*), so `build` and its chain exist | `GET /pipelines/6008` |
| 07:22:39–07:30:45 | p6008 `lint` runs; **12/12 lint jobs succeed** — they are the only successes on this pipeline | `GET /pipelines/6008/jobs?per_page=100&include_retried=true` (n=41) |
| 07:32:17.961 | `!648` merges — `docs(spec): audit every main.rs cite…`; changed **`docs/spec/tui/workspace-trust.md` only** | `GET /merge_requests/648/changes` |
| 07:32:19.541 | **p6009** created, `main` @ `61468dc2`, docs-only ⇒ no `build` stage at all (15 jobs) | `GET /pipelines/6009` |
| **07:32:19.862** | **Wave 1 — auto-cancel.** First p6008 job dies **321 ms** after p6009 exists | `79607 test` `finished_at` |
| 07:32:19.862–07:32:21.834 | 18 `interruptible: true` jobs canceled: `79607 test`, `79608 msrv-floor`, `79609 msrv-tightness`, `79610 first-set-gate`, `79611 feature-tui`, `79612 conformance`, `79613 tui-parity`, `79617 sage-bundle`, `79618 install-smoke`, `79619 bundle-smoke`, `79620 bundle-session-smoke`, `79622 workspace-trust-gate`, `79623 skills-advertised-gate`, `79624 openai-adapter-gate`, `79627 kanban-e2e`, `79628 sage-url-ownership`, `79630 m8-evidence-drift`, `79631 m8-evidence-staleness` | same endpoint |
| 07:33:26.172 / 07:33:31.046 / 07:33:48.795 | **Wave 1, running set.** The three running lint jobs drain ~90 s after the wave: `79606 fmt-clippy` (started 07:31:39.881), `79604 m8-gate-staleness` (07:30:45.179), `79605 system-prompt` (07:31:11.195) | same endpoint |
| **07:33:26.237 / 07:33:31.133** | **the protected spine STARTS, after Wave 1** — `79614 sage-node`, `79615 hunch-zipapp` (both `interruptible: false`, `needs: []`) | same endpoint |
| **07:38:00.940–07:38:01.050** | **Wave 2 — MANUAL pipeline cancel.** Exactly six rows die in 110 ms, and every one is `interruptible: false`: `79632 gate-verdict`, `79616 build`, `79621 dynmem-resident-budget`, `79625 surface-coverage-gate`, `79626 vendor-voice-gate`, `79629 plugin-confinement` — all `started_at: null`. `79632 gate-verdict` dies at 07:38:00.940, **28 ms before** `79616 build` at 07:38:00.968: the verdict job died in the same burst that killed the artifact it would have judged | same endpoint |
| 07:40:00.087 / 07:40:03.967 | **Wave 3.** The two *running* protected jobs are terminated: `79614 sage-node`, `79615 hunch-zipapp` | same endpoint |
| 07:40:04.820 | p6008 `finished_at`; status `canceled` | `GET /pipelines/6008` |

Census of p6008: **41 jobs = 12 success (all `lint`) / 29 canceled.** No other job ever ran.

## The waves partition EXACTLY along `interruptible`, and that is the finding

`auto_cancel: on_new_commit: interruptible` is set workflow-wide (`.gitlab-ci.yml` L57 @ `c349bf84`), so
it applies to `main` pushes too. It did its documented job: every job it took had `interruptible` at its
default `true`, and the protected set survived it untouched.

At `c349bf84` the protected set is `sage-node` (:1169), `hunch-zipapp` (:1209), `build` (:1252),
`dynmem-resident-budget` (:1491), `surface-coverage-gate` (:1541), `vendor-voice-gate` (:1552),
`plugin-confinement` (:1652), `gate-verdict` (:1849) — all `interruptible: false`. The Wave-2 list is
**exactly** that set. Nothing crosses over in either direction, on 29 canceled rows.

The proof that the spine was still alive when the docs-only push landed is `79614 sage-node:
started_at 07:33:26.237` — **65 seconds after Wave 1 finished**. It was queued, then dispatched, then
running until 07:40. `build` was queued behind it (`needs: [sage-node, hunch-zipapp]`, :1245) and never
started; had it started, it would have produced the artifact.

## So what actually destroyed the artifact

The manual pipeline cancel at 07:38Z. It took `79616 build` in the same 110 ms burst as the five other
protected jobs, and then killed the two protected jobs that were running. GitLab's manual cancel is
pipeline-scoped and ignores `interruptible`; only the new-commit auto-cancel honors it.

`c349bf84` is the newest release-input commit and its `build` never ran ⇒ **no artifact contains it.** The
instance closed with neither half — no artifact and no verdict for `c349bf84` — both owed to a later
release-input push.

## What else rode on that one cancel

- `79621 dynmem-resident-budget` — the #278 flip's **first blocking post-merge main execution**. Never
  started. (The flip's precondition greens were pre-flip probe jobs 78769/78797; this would have been
  the first post-flip main witness.) **Re-acquired on p6016** (`b34c2bc5`): `79719
  dynmem-resident-budget` success, `08:09:00.299Z → 08:14:29.488Z`, with the turn-8 drop
  `pre=9123296 post=7925442` and the terminal line `BOUND: max_delta=6475452 max_post=7930040
  limit=8388608 prompts=12 budget_kib=8192 PASS`. That is the first live post-flip execution on
  `main`.
- `79629 plugin-confinement` — #161's **first post-merge gate execution**. Never started. **Re-acquired
  on p6016**: `79727 plugin-confinement` success, `08:09:01.434Z → 08:15:29.474Z`, trace
  `SUMMARY leaves=12 leaf_execve=24 outside_writes=0 verdict=PASS`. Twelve leaves is the arm count at
  `b34c2bc5`; the #161 widening itself is not in this run.
- `79625`/`79626` — the coverage verdicts for the newest release-input commit. Never started; re-acquired
  on p6016 as `79723`/`79724` (both success, both `af=false`), and `79730 gate-verdict` consumed them
  (next section).

## Visibility (#197 recommendation 2) is provided — by `gate-verdict`

p6009's `79647 gate-verdict` is `success` (07:53:27.837 → 07:54:21.663, `af=false`) and says, in its own
words:

```
gate: surface-coverage-gate
  pipeline 6008 (canceled, sha c349bf84, main, created 2026-10-23T07:19:13.015Z)
  context: last completed verdict was PASSED (79167) at 5988 sha 8c4b505a — still not a verdict for the newest release-input change
  VERDICT: NO_VERDICT — status=canceled — selection/supersede timing; nothing was measured
gate: vendor-voice-gate
  … VERDICT: NO_VERDICT — status=canceled — selection/supersede timing; nothing was measured
verdicts: self-test=0 surface-coverage-gate=3 vendor-voice-gate=3
```

`79647`'s self-test passes first (all nine verdict classes reachable), so this is the selector working:
it refused to inherit the older `5988`/`8c4b505a` PASS as coverage for `c349bf84`. **A green `main`
with no artifact is therefore no longer silent** — which is the whole of recommendation 2, applied to
artifact *verdicts* rather than to the artifact's existence.

Note the scope distinction the trace itself draws: the gate jobs `79625`/`79626` are
`canceled, started_at=null`, but the pipeline was not idle — `79604`, `79605`, `79606`, `79614`, `79615`
all had non-null `started_at` when the cancel landed.

**The next release-input push then produced a real verdict, which is the design working.** p6016
(`b34c2bc5`, `crates/jack-dynmem/src/judge_child.rs`) is a release-input push, so it carried both the
artifact chain and the verdict job: `79730 gate-verdict` `success` (08:19:13.073Z → 08:21:04.464Z,
`af=false`), trace `coverage: tip == verdict sha (b34c2bc5); no movement` / `VERDICT: PASSED — the gate
ran and passed` for both gates. The build artifact is
`dist/jack-v0.2.0-gb34c2bc5f-linux-x64.tar.gz` (`79714 build`, `08:08:44.730Z`), and p6016 is terminal
**success** at 08:21:04.707Z — 34 jobs, 32 success, 2 failed with `af=true` (the two m8 evidence jobs,
red by design).

That does **not** retroactively cover `c349bf84`: the verdict names `b34c2bc5`, and the artifact is
named `b34c2bc5`. The `c349bf84` gap — no artifact carrying that commit as its own sha — stays open;
a later descendant artifact is the only thing that ever comes near it.

## The escape hatch (#197 recommendation 3) — still the only route out

`POST /projects/13/pipeline?ref=main` creates a pipeline whose `rules:changes` evaluate **true** even when
the head commit touched no build input, so it creates `build` and the chain. The issue body measured this
as pipeline 3774 vs 3773 on 2026-10-14; **not re-measured today**, and not used today — the next
release-input push covers the gap for free. That is exactly what happened: `!649` (`crates/**/*`, a
release-input member) merged at 08:03:03.731Z, and its push p6016 is the pipeline that produced the
next artifact and verdict (see the Visibility section).

## Recommended reading of a supersede-cancel

Do not hand-cancel a `main` pipeline whose protected chain is running. The cancel does not free a runner
slot that the protected jobs would have used later — it deletes the artifact, the gate verdicts, and any
first-execution witnesses riding that chain, and `main` stays green in a way no gate can see (only
`gate-verdict`'s `NO_VERDICT` shows it, and only on the *next* pipeline). If a `main` pipeline must be
superseded, prefer letting the protected chain finish, or accept the artifact gap knowingly.

## Not claimed

- No CI change is proposed here; recommendation 1 has already landed as `interruptible: false` and it
  worked. This page records a second instance and a scope distinction, not a defect.
- How often manual supersede-cancels occur — one measured instance.
- Whether a descendant artifact (`b34c2bc5`) is *acceptable* coverage for the release-input commit
  `c349bf84` in any sense beyond ancestry. The page records the shas; it does not rule on that policy.
- The `#161` widening's own witness. `79727` ran the script as it stands at `b34c2bc5` (12 leaves); the
  widened arm set is a later push's row, not this one.
