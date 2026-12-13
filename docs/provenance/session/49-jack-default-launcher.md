# Provenance — session — #49 dev-lane launcher default

The dev-lane launcher carries two arms since #533 (`claude-local`, `jack`), selected per lane by
`JACK_LANE_LAUNCHER`. #49's done-condition is that the dev lanes *are* Jack, so the arm a lane
reaches when nobody sets the variable is the whole question — an opt-in default leaves the
condition satisfied only by launchers that remember to opt in.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-13 | The default arm was `claude-local`: `LANE_LAUNCHER="${JACK_LANE_LAUNCHER:-claude-local}"`, so a bare invocation or an empty variable resolved to the reference runner and only an explicit `JACK_LANE_LAUNCHER=jack` reached Jack | read of the launcher's default line, and of the self-test rows pinning it (`a second, un-opted lane is still claude-local`, `lacks … is not on Jack`) | — | — |
| 2026-12-13 | Every lane is already on Jack regardless: all four dev lanes launch with `JACK_LANE_LAUNCHER=jack` set by the fleet supervisor, so the default was a fallback nothing depended on — which is why flipping it is safe rather than a behaviour change for running lanes | `ps -eo pid,args` shows `--name jack-core`, `jack-spec`, `jack-tools`, `jack-architect`, all via `/home/sniffski/.local/opt/jack/bin/jack`; no `claude` launcher is a dev lane | — | — |
| 2026-12-13 | The merge-rate half of "done when" already holds: the last 100 merged MRs on project 13 are 100 `by-jack`, 0 otherwise | `GET /projects/13/merge_requests?state=merged&per_page=100`, labels counted per MR | — | — |

**Pin caveat:** the lane and merge-rate rows are observations of the live fleet and repo at one
moment, not a replayable fixture; a day of sustained operation is the condition the issue states and
no single reading establishes it. The default flip is the part a test can hold, and the self-test
pins it in both directions — bare and empty resolve to the Jack arm (identical to asking for it by
name), and `claude-local` still resolves to the reference runner with its own env family, so the
move stays reversible by one variable.
