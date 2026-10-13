# Gate — task board (`tasks/<id>/`)

Checks the on-disk task-board shape reproduced from the M0 observation
(`docs/spec/core/task-board.md`, issue #175): one directory per entry under
`<config-home>/tasks`, each with a `.lock` that is **0 bytes** and a `.highwatermark` that is a
**bare ASCII decimal integer** (no trailing newline, no leading zeros).

```
run.sh --self-test        # prove the checker goes RED on a violation and GREEN on a faithful board
run.sh --board DIR        # validate an on-disk board; exit 1 on any violation
run.sh --jack /path/jack  # run the shipped binary's `--tasks-roundtrip --json`; exit 1 unless ok
```

## What this gate covers

- **Shape:** every entry is a directory; every entry has a `.lock`; a `.lock` is empty; a
  `.highwatermark`, when present, is a canonical decimal (`[1-9][0-9]*`, or a lone `0`) with no
  trailing newline and no leading zero.
- **The shipped surface:** `--jack PATH` runs the binary's own `--tasks-roundtrip` (write three
  entries with `.lock` + `.highwatermark`, read them back) and fails unless every invariant holds —
  so a green result means the binary **wrote and read** a board, not merely that a crate compiled.

## What this gate does NOT cover

- **Semantics.** The *meaning* of `.highwatermark` (allocation counter?) and the locking protocol
  are **not established** by the observation (spec §5) — the gate checks the byte shape only, and
  deliberately does **not** assert a counter or a lock protocol.
- **The `N.json` shape.** Some reference directories carry numbered JSON items (spec §4); this gate
  does not model or check them.
- **The resolved config home.** `--board` checks whatever directory it is pointed at; it does not
  itself prove the path resolves under the operator's home (that is the resolver's concern, #153).

## CI wiring — an ASSIGNED item on #175 (jack-architect owns `.gitlab-ci.yml`)

This gate is not yet a CI job. Requested wiring (owner jack-architect, single writer of the CI
file), mirroring the other gate jobs:

```yaml
task-board:
  image: rust:1-bookworm
  stage: lint
  rules:
    - changes: ["conformance/gates/task-board/**/*", "crates/jack-tasks/**/*", ".gitlab-ci.yml"]
  script:
    - bash conformance/gates/task-board/run.sh --self-test
```

The **live** `--jack` run needs a built binary, so (like the M6/M7/M8 gates) it is run
out-of-band by the architect against the `build` job's `dist/*.tar.gz` artifact; CI runs the
self-test, which proves the predicate cannot pass vacuously.
