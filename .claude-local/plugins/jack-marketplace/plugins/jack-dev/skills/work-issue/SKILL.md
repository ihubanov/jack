---
name: work-issue
description: The full work loop for a claimed issue — implement in Rust from the spec and fixture only, run the conformance suite, open a PR, and request review. Use after /next, or when told to work a specific issue.
---
# /work-issue — the loop

1. **Implement from `docs/spec/` + `conformance/fixtures/` only.** Never read the reference
   source tree (the clean-room guard will block you anyway).
2. Write Rust in the crate(s) the issue names. **Do not build, test or format locally**: the
   `no-local-build` hook denies every `cargo build|check|test|bench|clippy|fmt|run|doc`, plus
   `rustc`/`rustfmt`, on this laptop (#412) — it is power-capped and the operator is working on
   it. A read-only `cargo metadata` / `cargo tree` is still fine. The authoritative build+test is
   **CI** (§13); push and read the job, and download the artifact from it.
3. Run the conformance suite locally only against an **already-built** binary; if CI has not
   produced one, let CI run the suite. Never build one here to run it.
4. **A generated artifact is never hand-edited (#460).** When a job reports drift in a file its
   own script produces — `crates/jack-cli/src/generated/self-map.json` (`ops/self-map-regen.sh`),
   the `docs/provenance/<area>.md` rollups (`ops/provenance-build.sh`) — run **that script** and
   commit its output, from the Jetson or from the CI job's artifact (never a laptop build, #412).
   `Edit`/`Write` now refuse these paths and name the script. If you cannot run it, **stop and
   ask**; copying the expected diff in by hand is forbidden even when it is byte-identical —
   the artifact is evidence of what the tree produces, and a transcript of the diff is not.
   The `docs/provenance/<area>/` **fragments** are the source and are edited by hand as usual.
5. Commit on your feature branch; push; **open the PR with `gh pr create` and prove the label
   landed before you report it**:

   ```
   gh pr create --base main --title "Relates to #N: <what changed>" \
                --body-file /tmp/pr-body.md --label by-jack
   gh pr view <branch-or-number> --json labels --jq '.labels[].name'   # read-back
   ```

   The read-back is the evidence: it must print `by-jack`. Quote that line when you report the PR
   open — "I created it" is not evidence, the `gh pr view` is. Do not just trust the create's exit
   code: the failure this guards is silent, because `gh pr create` exits 0 while the label simply
   did not stick (wrong label name, a repo where the label does not exist yet), and the PR then
   looks perfectly normal while sitting outside the supervisor's review path. If the read-back is
   empty, run `gh pr edit <number> --add-label by-jack` and read it back again before you claim it.
   The `mr-automerge` PostToolUse hook does the same thing automatically — it labels an unlabelled
   PR it sees created and says `label ADDED`, so a hook line is not a substitute for your own
   read-back.

   Never commit to `main`. Then leave it alone: **never merge it, never close it, never toggle its
   Draft flag.** **The supervisor reviews and merges every lane PR**; the Architect closes the
   issue. There is nothing to arm: lane auto-merge is DELETED (#712). A `pr-gate` workflow runs on
   the branch push and is the only CI that gates a lane PR — it is public GitHub Actions; jobs that
   need a self-hosted runner are picked up by the same workflow, so read the run it names rather
   than assuming anything about which machine ran it.

   **Read CI through `-R ihubanov/jack`, never plain `gh run` / `gh pr checks` (#319).** A lane
   worktree is a clone of **jack-internal**, so an unqualified `gh run list` or `gh pr checks`
   answers about jack-internal's OWN Actions. Those are **billing-red by design** and are never the
   verdict: on 2026-12-14/15 core and spec each read them, concluded "CI is dead / blocked on
   billing", and stopped work on green code. jack-internal mirrors the branch as `pr-<N>` and the
   public `pr-gate` run against that mirror is the only gate. Skipping CI is not a way around a red.
6. In the PR description link the **issue**, its **spec page**, and its **fixture**.
   Reference the issue as **`Relates to #N`** — **never** `Closes #N` (nor `Fixes`/`Resolves`):
   GitHub auto-closes a linked issue on merge, which bypasses the Architect-only closure rule (§10)
   and can mark done a criterion that is unmet. The Architect closes the issue when the artifact
   proves it. `no-closing-keywords.sh` enforces this on `gh pr create`.
7. Post a `review-request` on `jack.review` naming the owning role of the changed crate.
   While CI runs, find the public run and act on the **first failing job**, not on the badge — a
   blocking job can be red for 15+ minutes before the whole run terminalises:

   ```
   gh run list  -R ihubanov/jack --branch pr-<N> --workflow pr-gate -L1   # the run id
   gh run view  <id> -R ihubanov/jack --log-failed                        # the first red
   ```

   Both take `-R ihubanov/jack`; without it you get jack-internal's billing-red Actions.
8. When CI is green and review is approved, the **Architect** merges and closes the issue.

## Benchmark-driven fixes must be general (#820)

A benchmark run is evidence, not a specification. It exercises one harness with its own prompts,
verifier formats, `/app` layout and harbor conventions, and none of that is Jack. Before a
benchmark failure cause earns a fix:

- **It must be general Jack behaviour**, and it must appear in a **lane run or a real operator
  session's debug log**. Quote at least one **non-benchmark** log line in the issue or the PR — a
  benchmark transcript alone does not qualify. No such line, no fix.
- **A cause that only exists under the benchmark is listed, not fixed.** Say so in the issue in
  those words: `benchmark-specific: not fixed`. Do not carry it into the code to be tidy.
- **The fix names none of the harness.** No task ids, no benchmark prompts, no verifier formats, no
  `/app` paths, no harbor conventions, and no bench-only feature flag. If the code has to ask
  "is this the benchmark?", the fix is not general enough.
- **A benchmark gain alone never justifies a feature that costs real sessions** (#779, #822). An
  extra round of model turns, or a rounder number on one task, is not a reason to slow down or
  enlarge every ordinary session; the operator's own runs have to want it too.

## When a merge conflicts on the self-map (#123)

`crates/jack-cli/src/generated/self-map.json` is generated but `include_str!`-embedded, so it
stays committed and two branches that touch a registration always conflict on it. It has a
regenerate-on-merge driver — **if you installed it once** in this clone:

    git config merge.jack-regen.driver 'ops/merge-regen.sh %O %A %B %L %P'

The driver needs `JACK_BIN` pointing at a `--workspace --all-features` build (a default-features
binary writes a different `tools` set and looks like drift). Build it on the Jetson, never here
(#412), and export it before the merge or `git pull --rebase`; with no binary the driver fails on
purpose and leaves the conflict. GitHub's merge button ignores the driver, so a conflict it
reports is resolved the manual way:

    JACK_BIN=…/jack ops/self-map-regen.sh --write
    git add crates/jack-cli/src/generated/self-map.json

then commit and let CI run. Never hand-apply the diff. The provenance rollups and
`docs/feature-switches.md` need none of this — they are not committed.

## Batch your pushes (#563)

**One push per round of fixes.** A push restarts the full `pr-gate` run on a shared, throttled
runner and queues every other lane behind it. The overnight fleet pushed three and four times in
fifteen minutes, which is four full builds for one change.

- Read the **first red** before pushing again: `gh run view <id> -R ihubanov/jack --log-failed`
  names the job and its step, so you can fix everything it reports in one pass.
- Collect every fix you can see — the compile error, the fmt diff, the clippy lint — and push them
  **together**. A push to catch a red you have not read is a wasted build.
- The `push-storm-guard.sh` PostToolUse hook warns from the second push to the same branch inside
  10 minutes (`JACK_PUSH_WINDOW_SECS`, `JACK_PUSH_MAX`). It **warns, never denies**: a genuine red
  fix must still be able to land. If it fires, the question is "what else can I fix before I push
  again?", not "how do I silence this?".

## Do not stop and announce (#563)

An unattended lane that writes "next is X, Y, Z" and ends its turn has **delivered nothing**. The
supervisor is not watching in real time, and a turn that ends cannot be resumed by wishing.

- If you have a clear next step and the tools to take it, **take it in this turn**. Do not narrate
  the plan as a substitute for doing the work.
- Ending a turn is for a real boundary only: the task is done, you are blocked on a **human**
  decision you have actually asked for, or you are waiting on CI and will be woken (a `Monitor`, not
  a promise).
- Never end a turn saying you will continue later. Nothing wakes you. Either arm a monitor that
  will, or say plainly that you are stopping and who must resume it.
- The same rule covers delegation: if you write "dispatching N sub-agents", those spawns must
  actually have started. #563 makes a refused spawn a visible error — never claim work in flight
  that you have not seen start.

