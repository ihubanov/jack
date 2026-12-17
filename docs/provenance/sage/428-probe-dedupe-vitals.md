---
issue: 428
area: sage
title: Deduplicate the startup placement/judge/rerank probe block and move vitals after first paint
observed: 2026-12-16
build: 0.2.3963
---

# #428 part 3 — probe dedupe and vitals ordering

## Observed behaviour (from issue #428)

In the `kai-agentic-fleet` debug log (pid 3510166, Jack 0.2.3963, laptop load ~50-60):

- ~10 s: the whole placement/judge/rerank probe block ran twice — lines #4-#14 and then again
  #15-#25.
- 12.7 s: `vitals: transcript-vectors 17472 of 17479` — the vitals pass over a 17k-chunk
  transcript ran before the first paint.

## Root cause

The SAGE startup path (`crates/jack-cli/src/sage.rs`) ensures Jack's own node via
`sage_node::ensure()` from more than one call site reached during a single session start:
`startup_notice()` and the session surface (`SageSurface::for_session()` / `session_surface()`)
each walked `SageSurface::from_env()`, and each in turn ran the placement/judge/rerank probe
block. With no process-wide once-guard, the block executed twice at startup.

Vitals (`crates/jack-cli/src/interactive.rs`) computed `startup_line_once()` before the first
paint, so the full `run_fast()` scan (including `transcript-vectors`) delayed the screen.

## Change

- `crates/jack-cli/src/sage.rs`: memoize the startup node ensure so the placement/judge/rerank
  probes run once per process, returning the same resolved URL to every later caller.
- `crates/jack-cli/src/interactive.rs`: move the vitals startup line after the first paint so the
  screen is drawn before the transcript scan runs.

## Verification

See the PR description; tests were run on jetson-agx-orin through `one-at-a-time`.
