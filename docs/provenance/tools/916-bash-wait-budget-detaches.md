# #916 (b) — a default `Bash` call waits 15 s, then detaches to the background

| Date | Change | Evidence | Spec | Files |
|---|---|---|---|---|
| 2026-12-15 | **A `Bash` call that named no `timeout` is waited on for `FOREGROUND_WAIT_MS` (15 s) and then handed to the background supervisor, unkilled.** `run` takes an `Option<(Duration, Arc<dyn BackgroundShells>)>` budget; on expiry `adopt_running` mints a job, registers it, creates its capture file, and a reaper takes over `wait`, forwards both drains into the file, and deposits the `ShellCompletion`. The result is an `Ok` carrying `background: true` and the `shell_id`, never an error. A caller that named a `timeout` keeps the old full wait and the deadline kill. `budget` is `None` on a platform without background shells, which is the exact pre-budget path | Issue #916, operator cost measurement: 1.7% of `Bash` calls held 40.3% of all `Bash` time and 34 calls over five minutes held 6.7 h between them. The live agent-turn slice showed the same shape (`Xvfb -screen` 212 s, parallel `cargo check` 218 s). `bash::a_default_call_detaches_instead_of_being_killed` drives a `sleep` past a shortened budget | — | `crates/jack-tools/src/bash.rs` |

## The observation

The measurement is why a fixed width was chosen rather than a longer wait, and it is worth recording
because "the default is already 120 s" reads like headroom:

- The distribution is bimodal. Most `Bash` calls are local reads and greps that return in well under
  a second; they are unaffected by any budget above a few seconds. The tail are builds, test runs and
  servers, which do not care about a few more seconds of waiting either.
- Nothing lands in the middle, so the budget does not have to be tuned against a real population of
  15–60 s commands — it only has to be shorter than the point where a caller stops gaining anything.
- The observe look already fires on a 60 s tick, i.e. longer than the budget, so the wait is not the
  mechanism that notices progress anyway. The looks keep running for a *background* job; the
  foreground wait was only ever holding the turn.

## Why the job is adopted, not re-spawned

The expensive half of a long call is already done by the time the budget expires — the process is
running, warm, and has written output. Killing it and re-running it through `spawn_background` would
discard that and double the cost. `adopt_running` therefore keeps the same session and process
group and takes over only the parts the returning call used to own: the drains (it *forwards* from
the channel receivers the drain threads feed, since those readers stay behind) and the reaping.

## Why `Ok` and not an error

A detached call has not failed, and reporting a failure invites the model to re-run a build to
find the same result twice. `interrupted` stays `false` for the same reason: nothing was signalled.

## What is deliberately not in this change

Any per-command history — no recorded durations, and no "this command was slow last time" memory.
Escalation is the explicit `timeout` field the caller already has; recording durations would add a
store and drift surface to answer a question the caller can state in one word. Also untouched:
`run_in_background` (unchanged, still checked first so a default-budget call that *also* carries it
cannot detach twice) and the observer, which already worked on a schedule longer than the budget.
