# Provenance — core

Observation-backed provenance for the **core** area (spec: `docs/spec/core/`). Append-only; add a row for each behavior. Part of the split index at `docs/provenance.md`.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-14 | #9 cost 3: `repeat-nudge` **detects repeats but does not prevent them** — it fired 739 times in 24 h while 6,002 redundant tool calls still went out, so the note is being ignored rather than over-read | census over the whole 24 h debug corpus (37 files under `~/.jack/debug/jack-*.txt`), counting the `repeat-nudge:` marker and grouping `tool-call name=` lines by (name, agent, canonical argument): 30,659 calls, 2,934 byte-identical argued extras costing 43,649,224 ms of 175,011,724 tool-ms (24.9 %), with one `ssh … jetson-agx-orin` cargo/fmt check repeated 73 times at 6.78 s each | `docs/spec/core/feature-switches.md` | none — counts in the #9 census comment |
| 2026-12-14 | #9 cost 3: the note is now sent on the **third and later** re-issue too, as a shorter reminder without the quotation — the old once-per-identity rule went silent exactly where the multi-repeat runs live | `repeat_nudge.rs` unit test `the_first_repeat_gets_the_note_and_later_ones_a_reminder`: the second observation quotes `its result was body`, the third starts `still identical to call 1` and does not re-quote, and a fourth is still annotated | `docs/spec/core/feature-switches.md` | none — assertion in-tree |
