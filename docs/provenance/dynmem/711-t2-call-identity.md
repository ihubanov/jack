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
- The pure module holds no bus, clock or lock. It is not wired, so nothing fires in a live turn yet.

## Established by

`crates/jack-core/src/companion_identity.rs` `mod tests` — 20 arms, including the two the rule
exists for (`a_re_read_after_a_write_to_that_path_is_not_waste`,
`a_repeat_after_a_state_change_is_not_waste`) and their negative controls (a write to a *different*
path still leaves a re-read as waste).
