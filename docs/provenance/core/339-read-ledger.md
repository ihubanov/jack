# Provenance — core — #339: a turn's read ranges survive the fold in a per-turn ledger

Observation-backed provenance for the #339 residual fix. Evidence rev is **`8d6332a5`**, the code
commit on this branch; every cite below is written as `path:LINE @ 8d6332a5` and resolves at that
rev. Base: `origin/main` **`e6137ee6`** (the `!803` merge of
`jack-core/344-345-sage-submit-signing`), which is this branch's merge-base. The merge sha is
**pending** (the MR is not merged).

Observed behaviour, from the live field report (issue #339, note 18372) and the `f0e3b0af` bundle
(the `!796` merge this fix extends): the
turn read `wire.rs` (2,093 lines) in six ranged reads (6 × ~350), wrote the map once, then said it
had **not** read 1-350 — a range it had read first — and re-read 1-350 and 351-700.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the unit and live-loop tests that drive it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **A folded request names every range the current turn read.** The fold's bounded read window is five tool rounds (`TOOL_ROUND_WINDOW`, `crates/jack-dynmem/src/virtualize.rs:730 @ 8d6332a5`; floor applied by `trim_tail_to_cap`, `crates/jack-dynmem/src/virtualize.rs:833 @ 8d6332a5`, via `tool_round_window_start`, `crates/jack-dynmem/src/virtualize.rs:739 @ 8d6332a5`). A read-then-write turn with six reads plus the write has **seven** rounds, so the window releases exactly the two oldest — which is why the live run re-read exactly 1-350 and 351-700. The fix keeps a compact ledger of the turn's reads, rebuilt from the **live transcript** (which the fold never mutates) on each request: `read_ledger::summary` (`crates/jack-core/src/read_ledger.rs:58 @ 8d6332a5`) scans from `live_ask_index`, records each successful `Read`/`read_file` call's numbered result (`numbered_range`, `crates/jack-core/src/read_ledger.rs:184 @ 8d6332a5`), merges adjacent ranges (`overlapping_ranges_merge`), understands the `cat`/`sed -n 'A,Bp'`/`head -n N` fallback shapes the field report used (`shell_read`, `crates/jack-core/src/read_ledger.rs:213 @ 8d6332a5`), and marks a file read then written (a failed tool call is never counted, `crates/jack-core/src/read_ledger.rs:70 @ 8d6332a5`). `request_messages` appends the ledger as a meta user message **after** `shape_request` returns folded (`crates/jack-core/src/agent.rs:2226 @ 8d6332a5`; `shape_request`'s `bool` is at `:2251`), so no fold can elide it, and it is refreshed after every read and write. The `--debug` witness is `jack-fold: read-ledger sid=… files=…` (`crates/jack-core/src/agent.rs:2237 @ 8d6332a5`). Bounded: at most `MAX_FILES = 96` distinct files (`crates/jack-core/src/read_ledger.rs:27 @ 8d6332a5`); past that an overflow line still states they were read. | Unit `merges_the_ranges_of_a_multi_chunk_read_and_marks_the_write` (`crates/jack-core/src/read_ledger.rs:373 @ 8d6332a5`): two chunks plus a write render `lines 1-700 (read, then written by you)`. Unit `a_write_does_not_erase_the_read_that_preceded_it` (`:403`): the live six-chunk shape renders `lines 1-2093` after the write. Unit `reads_before_the_live_ask_are_not_this_turn` (`:457`): a prior turn's read is excluded. Unit `shell_reads_are_tracked_by_range` (`:477`): `sed -n '318,576p'` and `cat` are recorded. Live loop `the_folded_request_still_names_every_range_the_turn_read` (`crates/jack-core/src/agent.rs:7488 @ 8d6332a5`) drives six ranged reads + a write through the real loop and asserts, at the write-decision request and the request after the write, that the first chunk's body is **absent** (`:7676`) while the ledger still names `lines 1-2093` (`:7672`) — so the arm cannot pass on an unfolded request. | — (no reference behaviour reproduced; Jack design) | — |

**Non-coverage / declared limits.** (1) The ledger records **that** a range was read, not its
content. If the model still needs the lines after they are folded, it must re-read them; the ledger
removes the "did I read this?" loop, which is the measured failure, not a content cache. (2) Ranges
come from the tool result's numbered lines or the call's `offset`/`limit`; an unnumbered read by a
shell command other than `cat`/`sed -n`/`head` is recorded as a whole-file read or not at all. (3)
The ledger is per turn: reads before the live ask are deliberately excluded, because the issue is a
single turn losing its own history, and folding across turns is the recall tier's job. (4) It is
added only when the fold actually engaged; below the budget nothing is elided, so there is nothing
to reconstruct.
