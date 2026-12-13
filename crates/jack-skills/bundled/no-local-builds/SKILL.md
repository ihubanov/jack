---
name: no-local-builds
description: Never build, compile, typecheck, or run tests on this machine — send builds to the project's remote CI instead. Use it before any build/compile/test command, before writing a subagent brief that might build, and whenever you are tempted to "just check it compiles". Off by default; switch it on per project for a machine that cannot take a local build.
---

# No local builds — send the build to CI

On a small or shared machine a local build does not just take time, it takes the box: one build can
hold gigabytes and peg every core, and the person working in front of it feels all of it. This skill
is the rule that keeps builds off the machine entirely and puts them where they belong — the
project's CI.

The tool layer already enforces the deny; this skill is the part that tells you where to go instead.

## Is it switched on here?

The gate is a setting, not a guess. It is on when `policy.local_build` in the project config, or the
`JACK_LOCAL_BUILD` environment variable, says so. When the deny fires, the tool layer refuses the
build verb and names this skill — treat that refusal as the setting being on, not as a problem to
route around.

If it is off, nothing changes and this skill does not apply.

## What counts as a local build

All of these, and the "lighter" variants of them — a smaller target, a `--no-default-features` pass or
"just to see if it compiles" are still builds:

| Kind | Examples |
|---|---|
| build | `cargo build`, `npm\|pnpm\|yarn run build`, `go build`, `docker build`, `make` |
| compile / typecheck | `tsc` (including `--noEmit`), `cargo check` |
| test | `cargo test`, `npm test`, `jest`, `vitest`, `playwright test` |
| lint that compiles | a linter with a full build behind it |

**`cargo check` is the usual trap.** It feels cheap, it compiles the dependency graph, and on a
cold target directory it is most of a build. If the setting is on, it goes to CI too.

## Where the build goes instead

Commit, push the branch, and open or update the pull request. The project's CI runs the build and the
tests; you read the run's result and fix what it names. That is the whole loop — an empty local
terminal is the sign it is working.

Use `/ci-watch` for the watching half. Two things it exists to stop:

- **Never merge on "no pending checks".** Right after a push the forge can return an empty check list
  because CI has not registered the run yet. A loop that only looks for `pending` then treats *empty*
  as green and merges untested code. Require the expected checks to exist **and** pass.
- **Read the conclusion field**, not the log text, to decide pass or fail.

## Subagents inherit this

Every brief you hand to a dev agent carries the rule, or the agent quietly builds:

> Do not build, compile, typecheck or run tests locally — the machine is off-limits for that. Commit,
> push the branch, and rely on the PR's CI.

Never tell an agent to "run the build and make it pass".

## Exceptions worth stating

A build may run locally when the change cannot be proved any other way and the cost is bounded — a
single small target, a binary that has to run on this machine, a repro that only reproduces here. Say
that you are making an exception and why, rather than doing it silently.
