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

## 4. What is allowed, and what is deliberately not widened

Read-only GETs remain allowed in every spelling (`curl …/projects/dreamteam%2Fjack/merge_requests/1152`),
because the guard's purpose is to stop a MUTATION, not to stop information. A merge call against a
different project is also allowed: this guard protects the Jack project, and widening it to every
project would break unrelated work for no security gain. #483 notes that the guard denies *every*
MR PUT/POST (undraft, pipeline run) rather than only merges; that breadth is unchanged here, by the
supervisor's instruction not to widen what the guard blocks.

## 5. The self-test, and the two failures it must catch

`--self-test` runs the **real script** with a stubbed `curl` and a throwaway `HOME`, so no network
and no real token are used. Eleven cases: 5 deny, 6 allow.

A check that has only ever been seen to pass is a claim, not a gate, so the cases were
negative-controlled by mutating the guard in place:

| mutant | expected | observed |
|---|---|---|
| restore the numeric-only regex (the live defect) | the 3 encoded-deny cases fail | 3 FAIL — encoded, `--request`, merge-trains all `allow` |
| make the label test unconditional (over-broad) | the 2 other-project allow cases fail | 2 FAIL — `projects/99` and `projects/other%2Fthing` denied |

The first mutant is the #483 bug reproduced through the test; the second proves the test also
forbids *widening*, which is the failure mode a careless "fix" for this issue would introduce.
