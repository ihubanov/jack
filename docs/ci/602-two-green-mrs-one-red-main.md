# #602 — two green MRs, one red main. A PROPOSAL, and the implementations that closed it.

**The failure, in the two shapes it actually took.** Main broke three times in two nights while every
merged MR was green on its own pipeline:

| incident | shape | what was green | what was red |
|---|---|---|---|
| !1543 (#596) | **path-rule blindness** — the MR's pipeline never *ran* the job | `feature-live-transport` and `msrv-floor` were absent from the pipeline by `changes:` rules, so nothing could fail | three background-relay tests, on main only |
| !1553 after !1546 (#598) | **semantic stale base** — two green trees, one red union | each MR green against its own base | the combination did not compile (`Event` gained `reasoning_tokens`; !1553's constructors never set it) |

These are different defects and no single mechanism sees both. That is the whole reason this issue
lists three options rather than one.

## What each option can see

| option | gap 1 (path-rule) | gap 2 (stale base) | state |
|---|---|---|---|
| 1. merged-results / merge trains | yes, by construction | yes, by construction | **unavailable on this tier** |
| 2. dep-edge audit + Rule D | **yes** | **no** — explicitly cannot | **merged** (!1561) |
| 3. refuse to arm on a stale base | no | **yes** | **merged** (!1566, fixed in !1567) |

## Option 1 — unavailable, and this is measured, not assumed

`GET /projects/13` **omits** `merge_pipelines_enabled` and `merge_trains_enabled` entirely (absent, not
`false`), and `/version` reports `{"version": "18.9.2", "enterprise": false}`. This is GitLab **CE**;
merged-results pipelines are a Premium feature. There is no setting to turn on. This option is closed
by the tier, and the other two exist because it is closed.

## Option 2 — the dependency-edge audit and Rule D (merged, !1561)

Generated mechanically from `cargo metadata --no-deps --format-version 1` — **18 workspace crates, 38
local path edges** — never hand-listed. Rule D fails `lint-gates` when a job's `changes:` set omits a
crate that its own test script compiles, so the !1543 shape cannot recur silently. Debt already on main
is **ratcheted**, not waived: a baseline line must be deleted when it is paid down, or the gate reds.

Two things it deliberately does not do: it cannot see gap 2 at all (each MR's inputs are internally
consistent — that is exactly why !1553 was green), and it does not try.

## Option 3 — refuse to arm on a base main has moved past (merged !1566, fixed !1567)

A pipeline is evidence about the tree it **ran on**. An MR pipeline runs on the MR's own base, so when
main moves in a region the MR also touches, the green is evidence about a tree that will not be the
merged tree. `ops/arm-eligible-mrs.sh` now reads `diff_refs.base_sha`, the main tip, and both changed-path
sets, and refuses to arm when they overlap.

**Scope is the design decision, and it was measured over the 20 most recent merged MRs.**

| rule | MRs blocked | runner-min of re-runs | what it buys |
|---|---|---|---|
| any movement at all | **10 / 20 (50%)** | **307** | catches gap 2, at 2.6× the cost |
| overlap only (**implemented**) | **4 / 20 (20%)** | **119** | catches gap 2, without freezing the fleet |
| moved, no overlap | 6 / 20 (30%) | 0 | harmless — correctly allowed |

Cost is the MR pipeline's own duration used as the proxy for the re-run it forces; median 1739 s. The
blunt rule would more than double the re-run cost **and** block half of all merges, and a guard that
blocks half the fleet gets disabled rather than obeyed — which is the failure mode that matters more
than the marginal catch rate.

The four MRs the overlap rule blocks are `!1564`, `!1557`, `!1553`, `!1552`. `!1553` is in that set, so
the rule catches the incident it exists for; `!1561`, `!1558` and the other six moved ranges are
correctly allowed because main's movement never entered a crate they touch.

Overlap is compared at crate granularity — `crates/<name>`, else the top-level component. Coarse on
purpose: it answers "same region of the tree", not "same hunk".

### Fail-closed, and the bug that made this necessary

Every unknown refuses: unreadable main tip, unreadable compare, unreachable base, a commit-list page
that comes back FULL without reaching the base, a diff page still FULL at the limit, a range over 200
commits.

The first cut of this guard was **wrong in the one direction that matters**, and it was caught before it
was trusted. It read `/repository/compare` and paginated on `has_more`. Measured on this instance:

| request | result |
|---|---|
| `from=7bdeead9 to=ff9aab52 per_page=20 page=1` | 21 diffs |
| `from=7bdeead9 to=ff9aab52 per_page=100` | 21 diffs |
| `from=7bdeead9 to=ff9aab52 per_page=20 page=2` | 21 diffs, **same first file** |
| `has_more` | **absent from the response entirely**, not false |

The endpoint ignores `per_page`/`page` and never signals truncation, so the pagination loop could never
iterate and a truncated diff array was indistinguishable from a complete one. Fewer paths on main makes
the movement look *disjoint* from the MR — and disjoint is the arm verdict. Verified against `git diff
--name-only` at increasing range sizes: complete at ~300 commits (584 paths, exact match), silently
truncated at ~600 (934 API paths vs **935** in git). The guard now reads two endpoints that do paginate
(`/repository/commits?ref_name=`, `/repository/commits/<sha>/diff`) and the self-test deliberately does
**not** stub the unprovable one, so a regression back to it cannot pass silently.

## Honest limits

- **A pipeline that never runs protects nothing.** As configured on this instance, the `arm-mrs` job is
  schedule-only and there are **zero pipeline schedules**, **zero schedule-sourced pipelines** in the
  last 300, and **no `ARM_MRS_TOKEN`** among the project's CI variables (4 total). The reconciler has
  been driven manually by sessions, not by CI. This guard is therefore correct and currently unexercised
  in CI — the same shape as #217's skipped-gate-is-not-a-pass, applied to the guard itself.
- Option 3 refuses to **arm** on a stale base; it does not **disarm** an MR armed before main moved.
  Main moves on most ticks, so disarming on each would thrash the fleet.
- Option 3 is main-targeted only. Another target branch's tip is a different question this evidence
  cannot answer.
- Rule D (option 2) cannot see gap 2, and option 3 cannot see gap 1. Neither substitutes for the other;
  between them both gaps are covered on the paths that actually ran.

## Status

Both gaps have a merged, green mechanism on main. Gap 1: !1552's rule fix plus Rule D in `lint-gates`
(!1561). Gap 2: the stale-base refusal (!1566, corrected in !1567; main `19dff857`, pipeline 10498
green 13/13).

The residual exposure is not in the guards, it is in the wiring: until a pipeline schedule and
`ARM_MRS_TOKEN` exist, the arm path does not run in CI at all.
