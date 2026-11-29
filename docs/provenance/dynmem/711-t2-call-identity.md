# Provenance — the T2 call identity (#711, #696)

**Measured, then implemented.** The waste population below comes from the block-5 **control** arm
behind #696 (82 trials, `~/jack592/tb/jobs/block5-control/*/agent/jack-debug.txt` on
`fdef-mac-mini`; counts taken from that log, never from transcripts). The module implements the
"identical" and "near-identical" cuts the analysis ranked, and nothing else.

## The population this exists for

Rounds spent on **passing** trials, by shape, in that arm:

| Shape | Rounds | Cut by this module |
|---|---|---|
| Re-read of a path already read, unchanged | 205 | `Waste::Reread` |
| Near-identical command (same body, one token differs) | 169 | `Waste::NearRepeat` |
| Immediately repeated identical command | 104 | `Waste::Repeat` |
| Inspection burst after a write (`JACK_VERIFY_SKIP_VERIFIED`) | 37 | no — that is the verify switch |
| Long model round with no tool call | 10 | no — stall terminator |
| Failed command retried with no change (T1) | 4 | no — T1 already covers it |

Total **378 rounds** of pure speed. T2 could see none of the first three: `CompanionEvent::ToolCall`
carried a `name` and no input, so two `Read`s of different files were one signature.

## The rule, and why it is not just "same call twice"

An identity alone over-fires. `make`, `make`, `make` is a rebuild loop, and a re-read after a write
is a *necessary* read, so both would be cut wrongly. The desk therefore holds a **generation**,
bumped by any state-changing call, and:

- a re-read of `P` counts as waste only if nothing wrote `P` since it was last read;
- a repeat counts as waste only if the generation has not moved since that identity was last seen.

A write through a shell redirect, `sed -i`, `mv`/`cp`/`rm`/`tee`/`touch`/`chmod`/`mkdir`, a heredoc
or a package install all bump it. `/dev/null` excluded, so `./build > /dev/null` stays repeatable.

## Bounds, named rather than assumed

- Mutation detection is a **marker scan**, not a shell parse. `git checkout`, `patch` and any other
  unmarked mutation miss, and a re-read after one is called waste — the error is a missed
  suppression, never a false one on a path that was not written.
- A quoted word directly after a flag is that flag's pattern, not a path, so `sed -n '1,20p' f`
  yields `f` alone. A pattern-only `grep` therefore contributes no path and cannot fire a re-read.
- The pure module holds no bus, clock or lock. It is judged on a pure API; the wiring into T2 passes
  it the event's own input and nothing else.

## Wired, and the fallback that keeps the old arms honest

`CompanionEvent::ToolCall` carries the call's `input`. T2 reduces it with
`companion_identity::canonical` and asks the desk; a `Waste` is the trigger. A call whose input is
`null` instead takes the **old name-level signature**, so every arm written before the identity
keeps exactly the behaviour it was written against and a null input is not silently read as "the
same call as the last one".

A success clears the repeat chain — T2 is a repeat with no *successful* result in between, which is
why the desk has a `progress` epoch separate from `generation`: a write and a success both end a
repeat, but only a write ends a re-read.

## Established by

`crates/jack-core/src/companion_identity.rs` `mod tests` — 20 arms, including the two the rule
exists for (`a_re_read_after_a_write_to_that_path_is_not_waste`,
`a_repeat_after_a_state_change_is_not_waste`) and their negative controls (a write to a *different*
path still leaves a re-read as waste).

`crates/jack-core/src/companion_steer.rs` `mod tests` — three arms on the wired arm itself
(`a_loop_is_the_same_call_not_the_same_tool`, `a_re_read_after_a_write_is_not_waste`,
`a_command_rewriting_a_file_makes_its_re_read_not_waste`), each with the negative half that would
pass if the identity were still the bare tool name.

`crates/jack-cli/tests/companion_steer_711.rs` — the acceptance arms at the **process boundary**,
over a scripted gateway with no egress: `t2_reread_of_an_unchanged_file_steers_once` (a real file
read twice, steered once) and `t2_reread_after_a_write_is_not_a_steer` (the identical re-read with
an `Edit` in between, then a second file's pair so the silence cannot pass on a dead desk — the
assertion is the exact suppressed count, 0 meaning dead and 2 meaning the write did not break the
chain).
