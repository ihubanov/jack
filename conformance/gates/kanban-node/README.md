# Gate — the delivery must not lie to the MODEL (#185 store lie, #191 delivery lie)

Two ways a tool result lied to the model, and this gate asserts the property they share: **what the
MODEL receives**.

1. **The store lie (#185).** `crates/jack-cli/src/sage.rs`'s `CliTransport::call` had an
   `is_kanban_tool` bypass that routed all four kanban tools (`sage_backlog`/`sage_task`/
   `sage_reflect`/`sage_turn`) into a process-local `KanbanStore` **before** the `TransportMode`
   match. On a machine with **no SAGE node** (nothing on `127.0.0.1:8097`, no ownership sentinel),
   `sage_backlog` returned `status: ok` with an **empty** board. A second task store (operator
   ruling `143cabe`: SAGE is the single store; a task is never deleted — it moves by status).
2. **The delivery lie (#191).** `turn::route_read_payload` (`crates/jack-cli/src/turn.rs`) treated
   ANY `Outcome.data` that is a JSON **array** as wire content blocks, and `agent.rs` lets those
   blocks WIN over the rendered string. `sage_backlog`'s `data` is the task list, so
   `render_backlog`'s text was **discarded** and the model was handed the raw list — `[]` for an
   empty board. **The store was not the only thing that lied; the delivery did.** Fixed here: an
   array is wire-shaped **only** as a non-empty array of real content blocks (`type` in
   `text`/`image`/`document`); every other array keeps the string and rides in the transcript.

## Why the gate reads the MODEL's content, not the `Outcome`

A gate on the `Outcome` (or on `--sage-board`) sails through #191: `--sage-board` is green right
now and the model got `[]`. So `check.py` applies the **delivery mapping** — a list `data` wins as
the model's content **only** when it is a genuine content-block array, else the string does
(`turn::route_read_payload` + `agent.rs`) — and asserts on that; it also accepts a real transcript
`tool_result` (`{"tool", "is_error", "model_content"}`), the exact bytes the model got.

```
run.sh --self-test                                  # prove the check goes RED when it should (§6.4.1)
run.sh --tool-result FILE --node HOST:PORT          # a `--invoke-tool <tool>` result, or a capture
run.sh --tool-result FILE --node-reachable 0        # assert reachability directly
```

## What this gate covers

- **The store lie**: a **kanban** tool must not return `status: ok` with no node reachable.
- **The model-received content (general, not SAGE-shaped)**: for **any** tool, the model must never
  receive a bare list that is not a genuine content-block array (`[]`, or a tool's own record list)
  — the #191 delivery lie. A real image `tool_result` array (#107) is legitimate and is not flagged.
- **Negative control** (`--self-test`): the buggy payloads (ok+empty/no node; a real capture with
  `model_content == []` or a raw task list) are planted and the check must go RED.

## What this gate does NOT cover

- **The live SAGE board READ** (`GET /v1/memory/tasks`). A live node is not stood up in CI; the
  read is exercised by `jack-sage`'s `backlog_reads_the_tasks_envelope_from_the_node` unit test
  against a mock listener.
- **The kanban write routes.** `sage_task` now rides the observed submit + task-status wire
  (#382), but no live node is stood up here. `sage_reflect`/`sage_turn` remain uncaptured and fail
  loudly by design. All are unit-tested in `jack-sage`; this gate is read-only.

## CI wiring — an ASSIGNED item (jack-architect owns `.gitlab-ci.yml`)

Requested wiring, mirroring the other gate jobs:

```yaml
kanban-node:
  image: rust:1-bookworm
  stage: lint
  rules:
    - changes: ["conformance/gates/kanban-node/**/*", "crates/jack-cli/src/sage.rs", "crates/jack-cli/src/turn.rs", ".gitlab-ci.yml"]
  script:
    - bash conformance/gates/kanban-node/run.sh --self-test
```

The `--tool-result` check needs a real tool result, so (like the M6/M7/M8 gates) it runs
out-of-band by the architect — against a `--invoke-tool` result **and** a captured turn
`tool_result`:

```
jack --invoke-tool sage_backlog --input '{}' > /tmp/r.json        # no node reachable
bash conformance/gates/kanban-node/run.sh --tool-result /tmp/r.json --node-reachable 0
# and read the REAL bytes the model received from a turn's request, then:
bash conformance/gates/kanban-node/run.sh --tool-result /tmp/captured-tool-result.json
```
