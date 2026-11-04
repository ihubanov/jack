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
5. Commit on your feature branch; push; **open an MR** (never commit to `main`).
   **Arm it immediately** — `PUT /projects/:id/merge_requests/:iid/merge` with
   `merge_when_pipeline_succeeds=true` — so it lands on green; an unarmed MR waits for a human
   (the Architect) who may be asleep. Create the MR with an explicit `-X POST` and the
   `mr-automerge` hook arms it for you; if you opened it another way, arm it yourself (a fresh MR
   answers `405` until its pipeline registers — retry).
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
