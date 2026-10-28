# Provenance — core — #339: a fold keeps the recent read window, not only the step in flight

Observation-backed provenance for the #339 fix. Evidence rev is **`c6fadf39`**, the last code commit
on this branch; every cite below is written as `path:LINE @ c6fadf39` and resolves at that rev.
Base: `origin/main` **`e9d95f57`** (the `!805` merge), which is this branch's merge-base and the
MR's `diff_refs.base_sha`. The merge sha is **pending** (the MR is not merged).

Observed behaviour, from the live field report (issue #339) and its transcript on this machine:
bundle `a0e8ed48` (main p6871), fresh session `5e5a44e7-f626-4781-b8ed-eef548f81220`, cwd
`jack-wt/jack-trial`. The task was to read seven saved reports (42–176 lines, 7,243–20,291 bytes
each — `_reports/s3-*.md`) plus `jack-cli.md` (47,827 bytes), append findings, and write after every
two reports. Over ~25 minutes of one turn the transcript recorded 193 tool calls and 200 tool results
(1,146,446 result characters); six of the seven reports were read more than once (per-file counts
4, 2, 3, 1, 6, 5 = 21 reads), the target file's mtime never changed in the observed window, and the
model re-read `jack-cli.md`'s existing "Session 3 findings" range (`sed -n '318,576p'`, later
`300,576p`) more than twenty times. The largest single result was 42,538 characters (~10,600
estimated tokens) against the fold's 8,000-token tail cap; two such reads cannot both survive the
cap. `Read` also refused every path (outside the workspace), so every read was a `Bash` `cat`/`sed`.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the unit and live-loop tests that drive it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-27 | **The fold keeps the recent read window, not only the step in flight.** #333's floor protects the newest assistant item — the round the next request consumes — and releases every earlier ("settled") round. That is not the working set of a read-then-write turn: each new read settles the previous one, so reading file 2 evicted file 1, and re-reading file 1 evicted file 2. `TOOL_ROUND_WINDOW = 5` (`crates/jack-dynmem/src/virtualize.rs:730 @ c6fadf39`) is the number the reference harness's micro-compaction keeps ("replace all but the most-recent N (5) bulky results", `docs/AGENTIC_HARNESS_SPEC.md` §5). `tool_round_window_start` (`crates/jack-dynmem/src/virtualize.rs:739 @ c6fadf39`) names the earliest of the five newest `tool_use` rounds, and `trim_tail_to_cap` takes the earlier of that index and `live_step_start` as the floor it may not cross (`crates/jack-dynmem/src/virtualize.rs:833 @ c6fadf39`). The window is bounded — five rounds, not the whole turn — so older rounds still fold and the cap still bounds a long loop. With two reads of ~10,000 estimated tokens each against the 8,000-token cap, both reads now reach the write request; before the change only the second did. | Unit `a_two_file_batch_keeps_both_reads_above_the_cap` (`crates/jack-dynmem/src/virtualize.rs:1607 @ c6fadf39`): the two-read batch holds both results above the cap. Unit `a_fold_keeps_the_recent_read_window_and_releases_older_rounds` (`crates/jack-dynmem/src/virtualize.rs:1523 @ c6fadf39`): seven reads of 5,000 tokens each against an 8,000-token cap keep the five newest (`r2`..`r6`) and release the two outside the window, and the real `fold_history` still ends on `r6`; the kept tail is exactly the window (25,005 tokens), the documented overtake. Live loop: `crates/jack-core/src/agent.rs` test `a_read_then_write_turn_keeps_the_pair_it_was_told_to_act_on` (`crates/jack-core/src/agent.rs:7247 @ c6fadf39`) drives the real loop over four two-file batches with a write after each, over ~10,000-token bodies; at every write request both files of the pair are present verbatim, the last request is folded, and the first pair is gone by the last write — so the arm cannot pass by pinning the whole turn. `--debug` names the overtake as `jack-fold: #339 read-window-kept sid=… tail_tokens=… cap=…` (`crates/jack-core/src/agent.rs:2376 @ c6fadf39`), computed by the unchanged `kept_tail_tokens`. | — (no reference behaviour reproduced; Jack design) | — |

**Superseded arm, named.** #333's unit `a_fold_keeps_the_round_in_flight_and_releases_settled_ones`
asserted that a two-round tail above the cap releases the settled pair. That expectation *is* the
#339 defect for a two-file batch, so the arm is replaced by
`a_fold_keeps_the_recent_read_window_and_releases_older_rounds` (same seven-read scenario, deeper
tail): it asserts the window survives **and** the rounds outside it are released. The replacement is
strictly stronger in the release direction (it proves the fold still engages on a long turn) and
newly asserts the retention the issue requires. Likewise the tool-pair arm of
`tail_overflows_is_the_same_trim_the_fold_performs` now needs more rounds than the window to reach
the cap; its capacity and pair-safety assertions are unchanged in kind.

**Non-coverage / declared limits.** (1) **Five rounds is the working set, not the whole turn.** A
turn that reads more than five files *without writing* still releases the earlier reads into
`older`/recall — by design, so the fold keeps bounding a long loop. The live task's own cadence
("write after every two files") needs two, and the observed turn also interleaved the target file's
section, so five covers pair + target with margin; it is not a guarantee that eight reads are all
retained at once. (2) **The cap is not scaled with the context window.** #333 offered that as the
alternative remedy and did not take it; this slice takes the third option (a bounded recent window)
and `DEFAULT_TOKEN_CAP` stays `8_000`. (3) **`tail_overflows` is silent when the whole overflow is
the window.** The re-fold predicate is "did the trim release anything", so a tail that consists only
of the recent window reports no overflow even above the cap; that is intentional (re-running recall
cannot shrink the working set) and the over-cap request is still named in `--debug` through
`kept_tail_tokens`. (4) **The live collapse is reproduced behaviourally, not end-to-end.** No test
drives a real model; the live-loop arm scripts the reads/writes the task text prescribes and asserts
the sent requests, which is the same seam the #333 arm uses. (5) **`Read` outside the workspace is
unchanged.** The live repro fell back to `Bash cat` because the scope gate refused the report paths;
that gate is deliberate (`docs/spec/core/cli-surface.md` §3) and is not widened here.
