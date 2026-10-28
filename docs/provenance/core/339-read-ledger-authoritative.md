# Provenance — core — #339: the read ledger is authoritative, with per-range summaries

Observation-backed provenance for the #339 follow-up. Two evidence revs, each declared per row:
**`42bb1cde`** (the ledger, its steps and its summaries) and **`53608d28`** (the requested-window
identity and the summary spacing). Every cite is written as `path:LINE @ <rev>` and resolves at that
rev. Base: `origin/main` **`bdcf8789`** (the `!808` merge of `jack-core/346-subagent-fold`), which
is this branch's merge-base. The merge sha is **pending** (the MR is not merged).

Observed behaviour, from the live retest (issue #339, note 18584) on main `c19638af` — the `p7021`
bundle, which already carries `!807`'s ledger: a fresh session was asked to read `wire.rs` once and
write the map once. The transcript shows `Read` at offsets 0, 400, 800, 1200, 1600, 2000 (the whole
file), then **again** at 1, 401, 801, 1201, 1601, 0 (the whole file a second time), a `Grep`, and one
`Write` — 12 reads where 6 were needed. The write happened once. The model also reported that
compaction dropped the chunks 401-800 and 1201-1600 although the ledger showed them read, and its
answer said it had re-read nothing, while the transcript shows every range read twice.

Two defects follow from that, and this change addresses both:

1. A ledger line that names only a range proves *that* the range was read but carries nothing from
   it. Once the body is folded, a range whose content is gone still looks unread to the model, so a
   second pass is rational. Each line now carries a deterministic summary of what the read returned.
2. The model cannot see its own earlier reads after the fold, so a self-report about the turn's
   process is memory, not observation. The ledger now states that it — not memory — is the record
   any such report must come from, and carries the multiplicity so the record can answer.

The mechanism is Jack's own design, not a reproduced reference behaviour; no reference execution
produced any row here. The evidence is the code seam plus the unit and live-loop tests that drive it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-28 | **Each read is recorded with the step that issued it, the number of times its range was read, and a deterministic summary of the result.** `read_ledger::summary` (`crates/jack-core/src/read_ledger.rs:84 @ 42bb1cde`) scans the turn from `live_ask_index` and counts one **step** per assistant round that issues at least one tool call (`:88`, increment `:98`), so a call's step is where the model can locate it in its own turn. A read is counted only when its tool result is present and not an error — a failed or never-returned call is not evidence of a read (`crates/jack-core/src/read_ledger.rs:105 @ 42bb1cde`; `!807`'s comment said this but its code still pushed a failed call's input-derived window). Each record's summary comes from the result text itself: the declarations the range carries (`fn`/`struct`/`enum`/`trait`/`impl`/`mod`/`const`/`static`/`type`/`macro_rules!`, public prefixes stripped), up to `MAX_SYMBOLS = 5` (`crates/jack-core/src/read_ledger.rs:40 @ 42bb1cde`) with a `(+N more)` count, or — when the range declares nothing — its first body line quoted to 72 characters (`summarize`, `crates/jack-core/src/read_ledger.rs:314 @ 42bb1cde`; `declaration`, `:360`). Ranges are rendered per read call rather than merged, so a partly overlapping re-read leaves both claims visible, and two records with the same range render as `already read at steps A, B (2 reads of this range — you re-read it)` (`render`, `crates/jack-core/src/read_ledger.rs:404 @ 42bb1cde`). The header states that the ledger is authoritative for any report about the turn's reads — `this ledger … not from memory` (`:409 @ 42bb1cde`) — and that a line naming two steps was re-read. The ledger is still appended after the fold (`crates/jack-core/src/agent.rs:2251 @ 42bb1cde`), so no fold can elide it. Bounded at `MAX_RANGES = 160` rendered range lines (`crates/jack-core/src/read_ledger.rs:37 @ 42bb1cde`); past that an overflow line states that more ranges were read. | Unit `names_each_range_with_its_step_and_a_summary` (`crates/jack-core/src/read_ledger.rs:558 @ 42bb1cde`): two chunks plus a write render `lines 1-350: already read at step 1 — summary: defines fn parse_wire` and `lines 351-700: already read at step 2 — summary: defines struct Frame`, with the write mark and the authoritative header asserted (`:604`). Unit `a_range_read_twice_says_so` (`:609`): the live shape — read, write, read the same range again — renders `lines 1-400: already read at steps 1, 3 (2 reads of this range — you re-read it)`, which is what the false "no range re-read" answer lacked. Unit `a_failed_read_is_not_evidence_of_a_read` (`:707`): an `is_error` result produces no ledger at all. Unit `a_partially_overlapping_re_read_keeps_both_ranges_visible` (`:778`): 1-350 then 300-399 render as two lines, not one merged claim. Live loop `the_folded_request_still_names_every_range_the_turn_read` (`crates/jack-core/src/agent.rs:7530 @ 42bb1cde`) drives six ranged reads + a write through the real loop and asserts, at the write-decision request and the request after the write, that a read is placed at its step (`:7721`), that the header is authoritative (`:7729`), and that the folded chunk's 90-character body rows are **absent** (`:7735`) while its summary is present — so the ledger, not the body, is what preserves the read fact. | — (no reference behaviour reproduced; Jack design) | — |
| 2026-10-28 | **A read's range is the window it REQUESTED, and a summary symbol keeps its space.** `coverage_of` (`crates/jack-core/src/read_ledger.rs:204 @ 53608d28`) derives `Range(offset, offset+limit-1)` from the request and consults the result's own numbering (`numbered_range`, `:231`) only when the read asked for no window; a request carrying a limit but no offset starts at line 1 (`:221`). The request is a read's identity: the same request twice must compare equal even when the file grew or shrank in between, or the ledger renders two unrelated ranges and loses the multiplicity it exists to carry. `declaration` (`:366`) joins keyword and name with a space, so a summary reads `defines fn parse_wire` rather than `defines fnparse_wire`. | Unit `names_each_range_with_its_step_and_a_summary` (`crates/jack-core/src/read_ledger.rs:564 @ 53608d28`) requests 350 lines from a result that carries 3 and still requires `lines 1-350 … defines fn parse_wire` (`:599`); `a_range_read_twice_says_so` (`:615`) requests the same 400-line window twice and requires `lines 1-400 … at steps 1, 3` (`:639`). The two live-loop arms measure body absence on the transcript with the ledger excluded — `marks` skips the ledger block (`crates/jack-core/src/agent.rs:7461 @ 53608d28`) and `body_text` drops it (`:7712`) — because the ledger quotes the folded range's first line by design and every chunk body carries its own 90-x rows; the needle is the chunk's own marker (`:7757`). | — (Jack design) | — |

**Non-coverage / declared limits.** (1) The summary is **structural**, not semantic: it names the
declarations or the first line, which anchors a range but does not replace the body if the model
genuinely needs the content again. (2) The directive that reports come from the ledger is text in
the ledger; the tests assert the record and the directive are present, not that the model obeys
them. Convergence — each file read once, the write reached — is the live acceptance on the issue,
and this provenance claims only the record, not the behaviour. (3) Multiplicity counts reads the
transcript still holds for the turn; reads before the live ask remain out of scope, as in `!807`.
(4) The ledger is still added only when the fold engaged; below the budget nothing is elided, so
there is nothing to reconstruct.
