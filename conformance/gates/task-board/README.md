# Gate — task board (local store + legacy journal direction)

**#436 (operator ruling, 2026-11-02) supersedes `143cabe` for tasks:** the authoritative task
store is now `jack-tasks::LocalTaskStore`, and the task tools are served locally. The `143cabe`
direction this gate checks still applies to the **legacy view + journal** (`--sage-wins`), and the
never-delete rule (`--no-delete`) applies to the whole crate. The gate does **not** check an
on-disk shape; it checks the **direction**:

```
run.sh --self-test              # prove every check goes RED when it should (plan §6.4.1)
run.sh --dump FILE             # validate a `jack --dump-tasks --json` payload
run.sh --sage-wins SAGE VIEW   # the legacy resolved view must agree with the raw rows
run.sh --no-delete SRC         # no delete/cleanup verb in the crate's production code
```

```
run.sh --self-test              # prove every check goes RED when it should (plan §6.4.1)
run.sh --dump FILE             # validate a `jack --dump-tasks --json` payload
run.sh --sage-wins SAGE VIEW   # the resolved view must agree with the raw SAGE rows
run.sh --no-delete SRC         # no delete/cleanup verb in the crate's production code
```

## What this gate covers

- **The legacy journal never wins on disagreement.** For every row the legacy source knows, the
  resolved view must show its **status** and must not mark it `pending`; a view row absent from
  that source must be `pending` (non-authoritative). This is the #175 accounting surface, not the
  authoritative #436 store.
- **No delete path.** `--no-delete` scans `crates/jack-tasks/src/lib.rs` production code (comments
  and the `#[cfg(test)]` module excluded) for a delete/cleanup verb. A finished task moves by
  **status**; the trail is the point.

## What this gate does NOT cover

- **The on-disk `tasks/<id>/` shape.** Deliberately dropped (see the spec's decision) — reproducing
  it would be the second store.
- **The live SAGE wire.** A live node is not stood up here; the direction is proven against a
  synthetic board and the shipped binary's self-contained `--tasks-sage-wins` surface.
- **The journal's own durability.** The journal is a cache; the gate does not test its I/O.

## CI wiring — an ASSIGNED item on #175 (jack-architect owns `.gitlab-ci.yml`)

Requested wiring, mirroring the other gate jobs:

```yaml
task-board:
  image: rust:1-bookworm
  stage: lint
  rules:
    - changes: ["conformance/gates/task-board/**/*", "crates/jack-tasks/**/*", ".gitlab-ci.yml"]
  script:
    - bash conformance/gates/task-board/run.sh --self-test
    - bash conformance/gates/task-board/run.sh --no-delete crates/jack-tasks/src/lib.rs
```

The live `--dump` check needs a built binary, so (like the M6/M7/M8 gates) it runs out-of-band by
the architect against the `build` job's artifact; CI runs the self-test and `--no-delete`.
