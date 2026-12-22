# 807 — a registered code block's anchor follows a splice

**Observation.** `splice_block` translated every other transcript anchor by `delta` — thinking
blocks, tool runs, `assistant_start`, `thinking_start`, notice details, queued rows — but had no
`code_blocks` arm. `commit_member` shifted the same set and also had none. Both splice the
transcript under a moving anchor.

**Why it matters.** `CodeBlock::start` addresses the transcript. Expanding a tool card or reasoning
block above an already-registered block moves the rows below it and leaves `start` stale. The next
assistant render then counts the numbering base as the registered blocks with `start < start` and
registers after `reg.retain(|b| b.start < from)`; a stale anchor that is too small keeps a block the
rewrite should have dropped, and the base no longer matches the retained set. `copy_code_block`
resolves by first `find(|b| b.number == number)`, so a `[copy]` press copies a different block's
text onto the clipboard — silently. This is the same mismatch #788 closed from the other side.

**RED.** `an_expansion_above_a_block_moves_its_anchor_807` registers two blocks, splices one row
into two in the gap strictly between them, and asserts both anchors. Before the fix the block below
stayed at 9 against an expected 10 (`left: 9`, `right: 10`); the block above correctly held still,
so the assertion is positional and not a blanket shift.

**GREEN.** With the arm added to both functions the test passes, the strengthened
`a_second_answers_block_gets_its_own_number_and_copies_its_own_source_788` passes, and the whole
`jack-tui` lib suite is 602 passed / 0 failed.

**Second finding, same review (F2).** That witness' name claimed each block copies its *own* source
but only inspected `copy_hint`, which is formatted from the argument number — it reads "copied block
1" even when number 1 resolved to block 2's text, the exact bug the numbering fixed. It now resolves
each number to its registered `source` and asserts `FIRST_ZZZ` is reachable only under 1 and
`SECOND_QQQ` only under 2.

**Policy.** Tests ran on jetson-agx-orin through `one-at-a-time`, with `--features tui` (the module
is behind `cfg(feature = "tui")`, so without it the filter matches nothing and reports 0 tests run).
Source tree and `CARGO_TARGET_DIR`/`TMPDIR` under `~/Documents`, per the disk rule.
