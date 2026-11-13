# Spec: worktree GC — the sweep contract, its modes, and what it may never remove

**Area:** `area::agents` · **Issue:** #550 · **Status:** contract + executable gate (implementation
of the sweep pending — the issue is the requirement, not a report of a shipped tool)
**Provenance class:** `own design` (Jack's own fleet hygiene; no product behaviour is reproduced).
**Observed subject:** `~/.local/state/jack-fleet/worktree-gc/worktree-gc.sh` — read as **behaviour to
describe**, never copied. Every claim about it below is either a `:line` in that file or a run of it
against a throwaway repo, and each is marked as such.

> **Clean-room.** No reference source was read. The supplied script is Jack-fleet's own catch-up
> tool, quoted here only as the behaviour that already exists on this laptop.

---

## 1. The rule

> **A worktree is removed only when nothing in it exists nowhere else, and every safety check that
> could stop a removal has actually run and answered "safe". A check that could not run is not a
> "safe" — it keeps the worktree.**

Three consequences the rest of this page pins:

1. **Spare is the default.** Every rule below is a *reason not to remove*. A worktree that fails no
   check is still only removed if a positive reason to remove it holds (§3).
2. **Nothing is created or destroyed in the branch namespace.** §4 I1.
3. **The decision is printed before it is taken.** §4 I6, §5.

## 2. What creates them

Two paths, neither with a matching removal, which is why growth is structural rather than accidental:

| Creator | Location | Reclaimed today |
|---|---|---|
| `Agent(..., isolation: "worktree")` | `<lane-wt>/.jack/worktrees/subagent-N` | only when the subagent makes **no** changes |
| Per-issue lane | one worktree per issue under `jack-wt/` | never |

Measured on this machine before this page was written: `git worktree list` in the primary checkout
returns **182** entries and `jack-wt/` holds **168** directories; `.jack/worktrees/` is currently
**empty** on every lane, which is the tell — subagent worktrees are created there and not reclaimed.

## 3. The four modes

The modes are named because the fleet's catch-up runs them in a specific order, and the order matters:
each later mode is more aggressive and is gated on a stronger claim about the branch.

| Mode | Positive reason to remove | Uses `--force`? | May be run in the default (dry) mode? |
|---|---|---|---|
| `audit` | none — **prints only**, removes nothing | no | yes, it *is* read-only |
| `retire` | the branch tip is an ancestor of `origin/main` (else `main`) **and** nothing is live **and** the idle rule holds | **no** | yes |
| `squash` | the branch is *not* an ancestor, but merging it into `origin/main` yields exactly the main tree (`merge-tree --write-tree` == main tree), i.e. a squash-merge already landed the net change — **and** nothing is live **and** idle holds | **no** | yes |
| `junk` | the worktree has **no modified tracked files** and its untracked files are **all** recognised cruft (`.keep`, `.tmp*`, `.watch-*`) — **and** nothing is live | **yes** | yes |

Recommended order, as the supplied script documents it: `audit` → `retire` → `squash` → `junk`.

**`junk` is the only mode that may pass `--force`.** That is the single most consequential fact on
this page: every safety property that protects a worktree from a non-forced removal must therefore be
re-checked inside `junk`, because `--force` does not consult git's own refusal (`§4 I2`).

## 4. Safety invariants

Each is an invariant, a reason it exists, and the check that grades it. The executable form is
`conformance/gates/worktree-gc/check.py`; invariant ids match the labels that gate prints.

### I1 — Never delete a branch, and never rewrite its reflog
Removing a worktree must not remove its branch, nor its reflog: a branch outlives any checkout.
**Measured:** after removing two worktrees in a throwaway repo, `git for-each-ref refs/heads/` still
lists both branches (`main`, plus each worktree's own branch). `git worktree remove` never touches
`refs/heads/` — I1 is about *not adding* branch deletion to the sweep.

### I2 — Never force a worktree that has tracked edits or non-junk untracked files
This is git's own protection, which `--force` bypasses.
**Measured:** `git worktree remove` on a worktree with one edited tracked file fails with
`fatal: '…' contains modified or untracked files, use --force to delete it` and the worktree remains.
So a non-forced removal is self-protecting; a forceed one is not. A sweep that force-removes must
therefore reproduce this test itself before forcing.

### I3 — Keep any worktree with a live process whose cwd is inside it
**Measured, and this is the rule the supplied script gets wrong in the worst way.** Its liveness test
builds a cwd set from `/proc` (`worktree-gc.sh:25`) and treats "not in the set" as "not live". With
`/proc` unavailable — macOS, a restricted container, a hardened runner — the set is empty, so *every*
worktree reads as dead. Running it with `/proc` redirected against a repo whose worktree held a live
`sleep` printed `DRYRUN would-remove …/busy`, i.e. **it would have removed a busy worktree**. The
contract is the opposite: if liveness cannot be established, the worktree is kept (`I5`).

### I4 — Protect read-only mirrors (`*-main-ro`) in **every** mode
These are reference checkouts; a sweep that removes one destroys a checkout the fleet re-reads.
**This is the gap in the supplied script.** Its guard is a single `case "$path" in *-main-ro) continue`
inside `retire` only (`worktree-gc.sh:57`). Measured per mode against a throwaway repo carrying a
worktree named `jack-main-ro`:

| Mode | `jack-main-ro` in the dry-run output? |
|---|---|
| `retire` | **no** — spared |
| `squash` | **yes** — `DRYRUN would-remove …/jack-main-ro (reread-main)` |
| `junk` | **yes**, and with `--force` — `DRYRUN would-remove --force …/jack-main-ro (reread-main)` |

The `junk` row is the load-bearing one: it is the only mode that forces, so an unprotected mirror
there is not merely a candidate for removal, it is a candidate for **unconditional** removal.

### I5 — An unprovable check spares
The consequence of I3 and I4 stated as its own rule, because it is the one a fresh implementation is
most likely to invert: a check that cannot run must not return "safe". `lsof`/`/proc` unavailable, a
`git` error reading status, an unreadable directory — each keeps the worktree.

### I6 — Dry run is the default
Running the sweep with no explicit instruction to act must **remove nothing** and print what it would
do. The supplied script defaults to dry (`DRYRUN="${DRYRUN:-1}"`, `worktree-gc.sh:22`) and returns
early from its single removal function (`:29`), which is the right shape; the contract fixes it.

## 5. Output contract

Every candidate removal is one line naming the **path**, the **reason**, and — in dry mode — that
nothing was done. The reason vocabulary is part of the contract, because a sweep that prints a path
with no reason cannot be reviewed:

```
DRYRUN would-remove <path> (merged)          # retire: ancestor of main, not live
DRYRUN would-remove <path> (squash-merged)   # squash: net change already in main
DRYRUN would-remove --force <path> (junk-only-untracked)
SPARED <path> (spared: <why>)                # <- required by this contract, absent from the observed script
```

And the **spared** half is mandatory: the issue asks the sweep to state the reason per entry for what
it *keeps* as well as what it removes, so an operator can see that `*-main-ro`, live, and dirty
worktrees were considered and deliberately kept. The supplied script prints only what it would
remove; a bare absence is indistinguishable from an entry that was never looked at.

## 6. The idle rule — a number and an owner are still owed

The issue requires that a sweep remove "merged and idle" worktrees, and that it **state the threshold
it used** rather than assume one. Two facts:

- The supplied script computes an age for the audit column only (`:47-48`) and the value appears
  nowhere in a removal condition — `age` is never read in the `retire`/`squash`/`junk` branches
  (`:55-69`). Measured: an abandoned merged worktree committed today is removed; the "idle" half of
  the rule **is not implemented**.
- **Threshold: UNMEASURED and UNOWNED.** This page does not invent one. It requires that whatever
  value the implementation chooses is (a) named in the output, and (b) an operator decision, because
  "idle" trades reclaimable disk against a human's unfinished work.

Until a value is ruled, the contract admits exactly one reading: a sweep in dry mode may *report*
age, and an acting sweep must not remove on age alone without the other positive reason also holding.

## 7. Held open — do not infer

- **I7 — spare a detached worktree.** A worktree on a detached HEAD holds commits that no ref points
  at, so **I1** ("never delete a branch") cannot protect it: there is no branch to protect. `junk`
  selects such a worktree if its tracked tree is clean and its untracked files are all cruft —
  measured: the worktree was removed, its commit remained in the object database but **reachable
  from 0 refs**, and a routine `git gc --prune=now` then made it unresolvable — lost. The contract
  therefore requires `junk` to **spare a detached worktree**, and says why, rather than letting the
  sweep inherit "no branch, so nothing to lose". This rule is graded as `I7`.
- **The subagent-worktree path is the larger volume and is not specifically addressed here.** A sweep
  over `git worktree list` reaches a subagent worktree only if it is registered; the reclaim rule for
  in-flight versus finished subagent work is #556-adjacent and out of scope for this page (§8).
- **`age` / idle threshold:** no number, no owner (§6).
- **No measurement of the fleet after a real sweep is claimed here.** The reclaim figures in the
  supplied script's README are that script's own historic run, not a result of this contract.

## 8. Out of scope

Rewriting the worktree layout or moving the `jack-wt` root; anything that touches branches, reflogs
or committed history; the herdr pane/workspace worktree path.

## 9. Where the contract is graded

`conformance/gates/worktree-gc/check.py` — stdlib-only, no network, no Cargo. It encodes each
invariant above as a decision over a described worktree and grades a policy against it:

- `--self-test` runs the suite against one mutant per invariant and requires **RED** for each, so no
  assertion is only ever seen to pass.
- with no subject it grades the contract's own conforming model (the requirement is executable before
  the sweep exists);
- `--cmd <path>` grades a real implementation by running it in **dry mode** on a throwaway repo and
  comparing the printed candidates against the contract — it never lets a graded subject act.

The gate is named in `.gitlab-ci.yml`; `conformance/gates/gate-wiring/check.sh` fails if it is not.
