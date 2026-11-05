# Provenance — core — #390: an armed turn is reminded to dispatch

**Jack's own design; no reference behavior was observed.** `docs/AGENTIC_HARNESS_SPEC.md` §11.5
specifies auto-dispatch as a turn-start decision: the directive is raised at turn start and, when
the enforcement gate is off, it is advisory only. Issue #390 measured the gap — armed turns that
never dispatched. This change adds a harness reminder; it does not change the ruled `gate=false`
default, and it does not change the directive text.

**The measurement is a timestamp-join, not the `auto-dispatch-outcome` trace.** The running lane
binaries are older than the trace: the outcome line lives at `crates/jack-core/src/agent.rs:1995` on
`origin/main` (added by `f4883461`), but merge `460bee59` and
`~/.local/opt/jack-trial-460b/bin/jack` both contain **zero** occurrences of it
(`git show 460bee59:crates/jack-core/src/agent.rs | grep -c auto-dispatch-outcome` → 0;
`strings <binary> | grep -c` → 0). The dispatch *decision* line (`armed=… reason=…`) is present in
`~/.jack/debug/*.txt`; each armed decision was joined to the next decision for the same session and
the tool calls in that window were read from the session transcript. Every number below comes from
that join and is stated as such.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-11-02 | **A `cd`-prefixed shell survey counts as read-only (#390).** The read-only classifier refused any segment whose program was not allowlisted, so `cd <repo> && grep …` — the shape of **20 414 of 23 098** (88%) of the lane's shell calls — classified as no read at all. In armed non-dispatching turns only **9 of 2 635** shell calls counted as reads. With `cd` accepted (it changes which tree the next segment reads and cannot write; every write disqualifier is evaluated first, so `cd x && rm -rf y` and `cd "$(…)"` stay non-reads) that rises to **473 of 2 635** (18.0%). | Implemented in `crates/jack-core/src/read_budget.rs` (`segment_is_read_only`). Graded both directions by `read_budget::tests::a_writing_shell_call_is_not_a_read` (the write forms, including `cd /repo && rm -rf crates`, must stay non-reads) and `read_budget::tests::a_cd_prefixed_survey_chain_counts_as_reads`. The 88% / 9-of-2635 / 473-of-2635 figures are the observation, taken over the lane transcripts. | `docs/AGENTIC_HARNESS_SPEC.md` §11.5 | — (unit fixture; no reference behavior reproduced) |
| 2026-11-02 | **An armed lead is reminded to hand the work off after six read-only calls in the turn (#390).** The armed directive says "read just enough to write a brief", and read-only inspection is deliberately exempt from the gate, so at the ruled `gate=false` default nothing bounds the warm-up. It does not bound itself: of the 66 armed turns that never dispatched, 35 did the work locally with `Write`/`Edit`, spending a median of **6** read-only calls before their first write (18 of 35 reached six). The existing lead reminder fires at `LEAD_NUDGE_BUDGET = 60` on an edit-streak window, which cannot help an armed turn: an armed lead never edits, so the streak never moves. The budget is therefore per-turn (`reads_this_turn`) and fires once, far earlier. | Implemented in `crates/jack-core/src/read_budget.rs` (`ARMED_INSPECTION_BUDGET`, `reads_this_turn`, `armed_inspection_nudge_message`) and wired in `crates/jack-core/src/agent.rs` (`append_lead_read_nudge`, latch cleared in `begin_dispatch`). Graded by `read_budget::tests::the_armed_inspection_budget_fires_well_before_the_lead_budget`, `read_budget::tests::the_armed_count_is_per_turn_not_since_the_last_edit` and `read_budget::tests::a_meta_block_does_not_start_a_new_counting_window`. The medians and counts are the observation, from the timestamp-join above. | `docs/AGENTIC_HARNESS_SPEC.md` §11.5 (§11.4 for the read budget it extends) | — (unit fixture; no reference behavior reproduced) |

**Non-coverage:** this does not prove armed turns now dispatch. The reminder is advisory like the
directive it accompanies, so the effect is measurable only on a lane run *after* the branch lands —
and the clean measurement needs the `auto-dispatch-outcome` trace in the running binary, which the
current lane builds do not carry. `reads_this_turn` anchors on the turn's opening **text-bearing**
user message: every tool round is also pushed as a non-meta user message, so keying on `!is_meta`
alone would anchor on the newest tool round and leave the budget unable to fire.
