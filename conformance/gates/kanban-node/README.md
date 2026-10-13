# Gate — kanban reaches the NODE, never a process-local store (#185)

The defect this gate exists for: `crates/jack-cli/src/sage.rs`'s `CliTransport::call` had an
`is_kanban_tool` bypass that routed **all four** kanban tools (`sage_backlog`/`sage_task`/
`sage_reflect`/`sage_turn`) into a process-local `KanbanStore` **before** the `TransportMode` match.
So on a machine with **no SAGE node** (nothing on `127.0.0.1:8097`, no ownership sentinel),
`sage_backlog` returned `status: ok` with an **empty** board, and Jack reported *"Board's empty"* to
the operator **as a fact**. It is a second task store (operator ruling `143cabe`: SAGE is the single
store; a task is never deleted — it moves by status).

This defect lived through a **fully green pipeline**, so a passing suite is not evidence. The gate's
one rule:

> A kanban tool MUST NOT return `ok` when no node is reachable.

An absent brain and an empty board must be distinguishable **in the tool result the model sees**.

```
run.sh --self-test                                  # prove the check goes RED when it should (§6.4.1)
run.sh --tool-result FILE --node HOST:PORT          # the shipped `--invoke-tool <tool>` result
run.sh --tool-result FILE --node-reachable 0        # assert reachability directly
```

## What this gate covers

- **The honesty rule** (`check_kanban`): given a `{tool, status, content, data}` result — exactly
  what `jack --invoke-tool sage_backlog` prints — and whether a node is reachable, a `status: ok`
  with no node reachable is a FAIL. That is the #185 lie, whether the board is empty or (wrongly)
  populated.
- **Negative control** (`--self-test`): the buggy payload (`ok` + empty, no node) is planted and the
  check must go RED; the honest error payload is planted and it must stay GREEN.

## What this gate does NOT cover

- **The live SAGE board READ** (`GET /v1/memory/tasks`). A live node is not stood up in CI; the
  read is exercised by `jack-beast`'s `backlog_reads_the_tasks_envelope_from_the_node` unit test
  against a mock listener.
- **The kanban write routes** (`sage_task`/`sage_reflect`/`sage_turn`). Not part of the captured
  wire; they fail loudly by design (unit-tested in `jack-beast`), read-only here.

## CI wiring — an ASSIGNED item on #185 (jack-architect owns `.gitlab-ci.yml`)

Requested wiring, mirroring the other gate jobs:

```yaml
kanban-node:
  image: rust:1-bookworm
  stage: lint
  rules:
    - changes: ["conformance/gates/kanban-node/**/*", "crates/jack-cli/src/sage.rs", ".gitlab-ci.yml"]
  script:
    - bash conformance/gates/kanban-node/run.sh --self-test
```

The `--tool-result` check needs a built binary, so (like the M6/M7/M8 gates) it runs out-of-band by
the architect against the `build` job's artifact:

```
jack --invoke-tool sage_backlog --input '{}' > /tmp/r.json   # with no node reachable
bash conformance/gates/kanban-node/run.sh --tool-result /tmp/r.json --node-reachable 0
```
