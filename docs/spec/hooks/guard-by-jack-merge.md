# Spec: by-jack merge guard — normalise the project reference before matching (#483)

**Area:** `area::hooks` · **Issue:** #483 · **Status:** in-tree guard (not a reference execution)
**Seam:** shipped `PreToolUse(Bash)` hook, `.claude-local/plugins/jack-marketplace/plugins/jack-dev/hooks/guard-by-jack-merge.sh`
**Fixture:** `conformance/fixtures/hooks/guard-by-jack-merge.json`
**Self-test:** `bash guard-by-jack-merge.sh --self-test` — run by the `clean-room-guard-selftest` CI job

> This page records a **Jack-side** guard, not an observation of the reference CLI. It is the
> sibling of `docs/spec/hooks/clean-room-guard.md`: both are `PreToolUse` hard filters, and both
> were found to have a hole they had never been shown to fail on.

---

## 1. The rule this enforces, and why it lives in git

Operator rule: an MR labelled `by-jack` is reviewed and merged by the **supervisor only** — a lane
must not merge it, nor arm auto-merge (`merge_when_pipeline_succeeds`), even on a green pipeline.
The guard denies the GitLab merge API call itself, before it executes.

Until 2026-11-05 that policy existed only as an **untracked** file in the main checkout
(`.claude-local/hooks/guard-by-jack-merge.sh`, `git status` reported `??`), registered in that
checkout's `.claude-local/settings.json`. It had no self-test and no CI job. So the policy that
protects every by-jack MR was invisible to review, absent from every clone, and — as §2 shows —
broken in a way nothing could have noticed.

## 2. The defect: one spelling walked around the guard

The guard resolved the project with `projects/[0-9]+/…`. The same API call spelled with the
**URL-encoded path** does not match that pattern:

| command | project ref | pre-fix result |
|---|---|---|
| `curl -X PUT …/projects/13/merge_requests/1152/merge` | `13` | **DENY** |
| `curl -X PUT …/projects/dreamteam%2Fjack/merge_requests/1152/merge` | `dreamteam%2Fjack` | **ALLOW** (bypass) |

Measured 2026-11-05 against the live guard: the numeric form printed a `permissionDecision: deny`,
the encoded form printed nothing and exited 0. `projects/dreamteam%2Fjack` was confirmed to resolve
to project id **13** through the API (`id: 13`, `path_with_namespace: dreamteam/jack`), so the
bypass addressed the real project and not a lookalike. A guard that a second spelling of the same
call walks around is not a guard.

## 3. The fix: decode, then compare

The reference is percent-decoded and compared against **both** the project id and the project path,
with a `.git` suffix and case tolerated, and any namespace prefix that still names the project
accepted. The label read then uses the **percent-encoded** ref, so every spelling reaches the same
MR rather than a project the API would reject.

Normalisation happens *before* every decision that depends on the project — the fail-closed arms
included. A guard normalising in one branch and not another would just move the hole.

### 3.1 Two defects the first draft shipped, found by adversarial review

The first version of this fix passed its own self-test and was still wrong. Both defects are
recorded here because they are the failure modes of "normalise the ref", not incidental slips.

**`rstrip('.git')` widens the guard to other projects.** `rstrip` takes a character *set*, not a
suffix, so it strips any trailing run of `{., g, i, t}`: `dreamteam/jackit` → `dreamteam/jack`,
and likewise `jackt`, `jackiiii`, `jack.t`. The guard then treated an unrelated project as Jack and
read **project 13's MR of the same number** — a false deny on another team's MR, which is exactly
the widening this issue was told not to introduce. The fix is an explicit `endswith('.git')` check
so only that suffix is removed.

**`--request=PUT` walked around the mutation detector.** The write-verb test required whitespace
after `--request`, so the `=` form matched nothing and the guard exited before parsing. Same class
as #483 itself: one spelling of the same call, outside the guard. `-X=PUT`, `--request=PUT` and
the space forms are all matched now.

**Quoting inside the ref** (`projects/dreamteam%2F"jack"/…`) also slipped through, because the
guard matched the literal characters while the shell removes the quotes and requests the Jack
project. Quote characters are stripped from the ref before decoding.

## 4. What is allowed, and what is deliberately not widened

Read-only GETs remain allowed in every spelling (`curl …/projects/dreamteam%2Fjack/merge_requests/1152`),
because the guard's purpose is to stop a MUTATION, not to stop information. A merge call against a
different project is also allowed: this guard protects the Jack project, and widening it to every
project would break unrelated work for no security gain. A project whose name merely *shares a
prefix* with the Jack project (`jackit`, `jackt`, `jackiiii`, `jack.t`) is a different project and is
allowed — §3.1 is how that was got wrong. #483 notes that the guard denies *every* MR PUT/POST
(undraft, pipeline run) rather than only merges; that breadth is unchanged here, by the
supervisor's instruction not to widen what the guard blocks.

## 5. The self-test, and the failures it must catch

`--self-test` runs the **real script** with a stubbed `curl` and a throwaway `HOME`, so no network
and no real token are used. Twenty cases: 10 deny, 10 allow.

The stub answers labels from the URL's **project** (project 13 / `dreamteam%2Fjack` answers
`by-jack`, every other project answers `bug`), not from the MR number. That detail is what makes
the lookalike cases load-bearing: an earlier stub returned the same labels for every URL, so the
`jackit` case passed even when normalisation collapsed it onto `jack` — the test was green and the
widening was live.

A check that has only ever been seen to pass is a claim, not a gate, so the cases were
negative-controlled by mutating the guard in place:

| mutant | expected | observed |
|---|---|---|
| restore the numeric-only regex (the live #483 defect) | the encoded-deny cases fail | 3 FAIL — encoded, `--request`, merge-trains all `allow` |
| restore `rstrip('.git')` (the widening) | the lookalike allow cases fail | 4 FAIL — `jackit`/`jackt`/`jackiiii`/`jack.t` denied, each naming project 13 as the label-read URL |
| drop the quote-stripping | the quote-split deny case fails | 1 FAIL — allowed, reading `dreamteam%2F%22jack%22` |
| make the label test unconditional (over-broad) | the other-project allow cases fail | 2 FAIL — `projects/99` and `projects/other%2Fthing` denied |
| make the label test `false` (inert guard) | every deny case fails | 10 FAIL |

The first mutant is the #483 bug reproduced through the test; the second is the widening a careless
"normalise it" introduces; the last proves the test cannot pass with the guard doing nothing.

