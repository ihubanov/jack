# #197 (harder half) — two green branches, one red tree. A PROPOSAL, not an implementation.

**The failure, stated exactly.** !305 was green on its own pipeline (3927, `msrv-floor` included) and red on the merged tree (main, 3943). Neither branch's own evidence was wrong. A green MR pipeline tests `branch ∪ base`, and the base keeps moving, so it cannot see the merge of two *peers*. That is the half `auto_cancel_pending_pipelines: disabled` did **not** fix.

## The finding that decides the shape

**This instance is GitLab CE 18.9.2** (`/version` → `enterprise:false`; project `license: n/a`; `merge_pipelines_enabled` unset). **Merged-results pipelines and merge trains are Premium features. They are not available here.** The option you asked me to weigh first is therefore off the table — not by cost, by licence tier.

## Recommendation (first): the post-merge guard, PLUS a merge gate — cost ≈ 0 runner minutes

1. **`only_allow_merge_if_pipeline_succeeds = true`** (project setting; currently **`false`**). An MR may not merge unless *its own* pipeline is green. Today it is false, which is why a red MR can still land.
2. **Serialise the merge window** — the thing a merge train gives you and CE does not: only ONE MWPS is armed to land at a time, and the next is armed only once **main's** pipeline is green. This is a process guard, not config; it can be driven by the existing `arm-mrs` job instead of by hand.
3. **Main's pipeline must run the gate family the merge touched.** Main already runs the full family on `crates/**`/CI changes; the guard is that a **red main freezes arming** — no new MWPS until main is green.

**Runner-minute cost: ≈ 0.** No new jobs; it reuses the family main already runs.

## The option that is actually unavailable, and its cost if it were not

A merged-results pipeline re-runs the **whole** pipeline against `branch ∪ current main` for every MR. On this runner that is roughly a **second heavy stage per MR**: `build` alone is ~9 min by design, and the full MR pipeline is ~29–38 jobs. With the nine MRs that saturated the runner today, that would have added on the order of **nine more heavy stages** to a queue you measured as "two diagnostic jobs queued behind them for over half an hour". It is the *right* fix and it is the *wrong* trade on a single runner — but it is moot: CE does not offer it.

## What happens to the OTHER open MRs when main goes red — today vs proposed

- **Today**: they keep merging. `only_allow_merge_if_pipeline_succeeds=false`, so each peer is judged only on its own green branch pipeline and lands **on top of a red main**. That is exactly how one break became four on the mouse work.
- **Proposed**: a red main **freezes arming**. Open MRs are not re-run (no runner cost) and are not blocked on their own merit — they simply **queue** until main is green, then land one at a time. Nothing about an open MR's own evidence changes; only the *order* and the *pause* do.

## Where the operator's call is needed (AWAITING OPERATOR)
- Flipping `only_allow_merge_if_pipeline_succeeds` and any merge-train-style setting is a **project setting** — yours. I have changed nothing.
- The serialisation guard needs a home: extend `arm-mrs` (it already arms/merges), or a new small bot. That is a `.gitlab-ci.yml` change — also yours.
- If you would rather have the CE-compatible *pre-merge* variant (an authored job that `git merge origin/main` into the branch and runs the touched gates), say so and I will size it — it is real runner minutes, not zero.
