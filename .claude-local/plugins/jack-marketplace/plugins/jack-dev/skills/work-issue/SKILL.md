---
name: work-issue
description: The full work loop for a claimed issue — implement in Rust from the spec and fixture only, run the conformance suite, open an MR, and request review. Use after /next, or when told to work a specific issue.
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
5. Commit on your feature branch; push; **open the MR through `ops/mr-create.sh`** — never
   hand-roll `glab mr create` or the `-o merge_request.create` push form:

   ```
   ops/mr-create.sh --source-branch <br> --title "Relates to #N: <what changed>" \
                    --description-file /tmp/mr-body.md
   ```

   The helper sets `labels=by-jack` in the create POST, then **GETs the MR back and exits non-zero
   unless GitLab stored the label** (5 = label missing, 4 = no open MR for the branch, 3 = the
   read-back failed). Quote its output line when you report the MR open — "I created it" is not
   evidence, the GET is. This is a hard-won rule, not ceremony: `glab mr create --fill` and the
   `-o merge_request.create` push form both **exit 0 in silence** while sending no label, and the
   MR then looks perfectly normal while sitting outside the supervisor's review path.
   Never commit to `main`. Then leave it alone: **never arm it** (`merge_when_pipeline_succeeds`),
   never merge it, never close it, and never toggle its Draft flag. **The supervisor reviews and
   merges every lane MR**; the Architect closes the issue. You do not merge, and there is nothing to
   arm: lane auto-merge is DELETED (#712), not merely labelled off. The scheduled `arm-mrs`
   reconciler and `ops/arm-eligible-mrs.sh` are gone, so no timer will merge on your behalf. If an MR
   somehow went up without `by-jack`, `mr-automerge` now **adds the label** instead of arming — it
   reports `label ADDED … Nothing was armed`, and never merges.
6. In the MR description link the **issue**, its **spec page**, and its **fixture**.
   Reference the issue as **`Relates to #N`** — **never** `Closes #N` (nor `Fixes`/`Resolves`):
   those keywords let GitLab auto-close the issue on merge, which bypasses the Architect-only
   closure rule (§10) and can mark done a criterion that is unmet. The Architect closes the
   issue when the artifact proves it.
7. Post a `review-request` on `jack.review` naming the owning role of the changed crate.
   While CI runs, watch with `python3 ops/ci-watch.py --pipeline <id>` and act on the first
   `EARLY-RED` (it names the job and id), not on the pipeline badge — a blocking job can be red
   for 15+ minutes before the pipeline terminalises (#477).
8. When CI is green and review is approved, the **Architect** merges and closes the issue.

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

**One push per round of fixes.** A push restarts the full pipeline on a shared, throttled runner
and queues every other lane behind it. The overnight fleet pushed three and four times in fifteen
minutes, which is four full builds for one change.

- Read the **first red** before pushing again: `ops/ci-watch.py --pipeline <id>` names the job and
  its id on `EARLY-RED`, so you can fix everything it reports in one pass.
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

