# Gate — end-to-end board read AND write THROUGH Jack's own SAGE node (#191, #382)

The kanban-to-node gate (`../kanban-node/`) is **unit-tested only**: it parses `turn.rs`, proves the
`WIRE_BLOCK_TYPES` mirror, and applies the delivery mapping to a captured tool result — but **no
test has ever read a board through Jack's own SAGE node**. #185 moved the kanban tools onto the
node; #191 fixed the delivery; the live path was never exercised. This gate stands it up for real.

## What it does, step by step

1. **Jack's own node.** The gate stands the **shipped** node (`sage-gui serve`, the same four
   `SAGE_*` isolation envs `sage_node::spawn_and_wait` hands it) up on freshly-chosen free ports and
   records Jack's ownership sentinel, then `jack --invoke-tool sage_backlog` under a scratch
   `JACK_CONFIG_DIR` makes `sage_node::ensure()` **attach** to that live node and read the board
   (attach-or-start, #147). The node binary is the shipped one, and the READ path is the shipped one;
   only the node's *start* is performed by the gate here — see the #218 note below. (The port comes
   from the sentinel at runtime, never invented here.)
2. **A task really exists on that node.** A seed task is created through the **node's own API** —
   never a process-local store (operator ruling `143cabe`).
3. **Which write path seeds the READ leg.** The step-4 READ-delivery assertion is deliberately kept
   independent of the write path: the seed goes through **the node's own auto-import** — a
   `pending-import.json` under Jack's SAGE data root, which the node signs and submits with its OWN
   key at startup (`cmd/sage-gui`, `autoImport`; `memory_type=task`, `task_status=planned`). That is
   the node's own API, not a second store (operator ruling `143cabe`). The write path gets its own
   leg at step 6.
4. **The DELIVERED board is real, not `[]`.** After the seed, the model-received `sage_backlog`
   content must be the rendered **string** carrying the task — not the raw task array and not `[]`
   (the #191 delivery lie) — and the node's `data` must be the non-empty task list.
5. **The foreign-brain refusal is provable.** With a sentinel naming a **DEAD pid** at Jack's
   recorded address and a FOREIGN listener answering there, `sage_backlog` must **REFUSE**, naming
   the foreign brain — never attach (`sage_node::node_is_jacks` requires a LIVE pid **and** a live
   port).
6. **`sage_task` CREATE and ADVANCE are STORED on the node (#382).** `jack --invoke-tool sage_task`
   creates a task (observed `POST /v1/memory/submit` with `memory_type:"task"`,
   `task_status:"planned"`), advances the returned id to `in_progress` (observed
   `PUT /v1/memory/{id}/task-status`), and a follow-up `sage_backlog` must list it under that id at
   the advanced status. The write results only echo the request (`wire.rs::advance_task` inserts
   `memory_id`/`task_status` client-side), so the board read back is the evidence; each call is its
   own process, so the read-back is also a **persistence** witness — a later node still lists what
   the writer stored.

**No port is hardcoded or mirrored (#195).** The address a running node binds is chosen at START
time and recorded in Jack's own **sentinel** `<config home>/sage/jack-node.json`
(`{"pid","addr","ports":{…}}`). The gate reads the address **from that sentinel at runtime**, for
both the "the read came from Jack's OWN node" assertion (a LIVE sentinel pid + an answering address,
step 4) and the foreign-listener control (step 5). A gate asserting a constant passes today and
breaks the moment the host changes — which is exactly what #195 was.

**The sentinel is read DURING the run (#218).** #218 stops the node — and removes the sentinel —
when the last attacher exits, so a post-exit read would find nothing and could no longer prove step
4. `jack` is run in the background and the sentinel polled while it is alive; the ownership predicate
is evaluated on that **live** snapshot. A missing sentinel is still a RED (the poll never captures
one), never a vacuous pass.

**Why the gate stands the node up (#218).** #218 also stops the node a `jack` run STARTS when that
run exits, and the node's own `autoImport` submits the seeded task only after a **~5s** startup delay
(`cmd/sage-gui/node.go`) before removing `pending-import.json`. A begin-and-immediately-read run
therefore tears its node down long before the seed lands. The pre-#218 gate never noticed because it
RETRIED: retry 1 started the node, retry 2 ATTACHED to the same still-running node, by which time the
import had landed — teardown removed that persistence, so every retry became a fresh node that died
in <5s and the seed never landed (observed: 90s of an empty board). So the gate starts the node once,
waits for the import to land (the node's own `import-done.txt`), and lets `jack` attach and read.
Jack's own *start* path is covered by `ops/sage-url-ownership-gate.sh` CASE C.

## Usage

```
run.sh --self-test                                    # CI-safe; no node, no network
run.sh --e2e                                          # the live driver
run.sh --assert-delivery FILE [--marker M]            # one captured `--invoke-tool` result
run.sh --assert-ownership FILE                        # one captured result is the refusal
```

`--e2e` env: `JACK_BIN` (required, the installed binary), `JACK_SAGE_BIN` (installed `sage-gui`;
optional — the bundle beside the binary is found via `find_bin`), `JACK_E2E_TIMEOUT` (default 90s).

## Verified

Run on the CI-built artifact in an **isolated container** (`--network none`), against the node the
binary starts itself, with the **pinned** `sage-gui` (v11.23.23 / `96c2975`): **PASS** — step 5
refused a foreign listener with no sentinel, and step 4 delivered `"SAGE board: 1 open task(s):\n-
[planned] [TASK] jack-e2e-probe-… (…)"` with `data` the real task list. The same gate went **RED**
with a named reason against an old `sage-gui` `dev` build — proof the assertion reads the REAL
board, not a vacuous pass.

## Why the gate reads the MODEL's content

A gate on the `Outcome` (or on `--sage-board`) sails through #191: `--sage-board` is green and the
model got `[]`. So the check applies the **delivery mapping** — a list `data` wins as the model's
content **only** when it is a genuine content-block array, else the string does
(`turn::route_read_payload` + `agent.rs:432`) — and asserts on that.

## Negative control (`--self-test`, plan §6.4.1)

The RED branches are planted and the check must go RED: the model handed `[]` for a non-empty
board; the model handed the raw task array; `ok` with no marker task; `ok` with an empty string;
`ok` when the node is absent; **and** jack attaching to a foreign node on its own port. The
`WIRE_BLOCK_TYPES` mirror and `JACK_NODE_ADDR` are re-parsed from the shipped source on every run.

## What this gate does NOT cover

- **`done`/`dropped` on the board.** Step 6 advances to `in_progress` and asserts that status on
  the read-back; whether the node keeps completed tasks on the open board is not asserted.
- **Concurrent writers / idempotency on the live node.** The create route's permanent-idempotency
  key is pinned by `jack-sage`'s unit tests, not exercised twice here.
- **Exact assignee isolation across agents.** The seed and the read use the same agent key, so the
  board's `assignee = caller` filter is exercised for the same agent only.
- **Tenancy / multi-agent / governance onboarding.**
- **The pinned `sage-gui` build's behaviour on the operator's host.** The gate runs on the runner
  (isolated network namespace), never against the host's live node on 8099/26656.

## Why it runs on the runner, not the laptop

Starting a second node on the operator's host risks a CometBFT peer dial to the live node on
`26656` (#195). A CI job gives an isolated network namespace for free: the node binds its own
loopback ports and cannot reach the host. The gate is written to run **after** #195's free-port
path lands; the harness itself is portable and runs in any isolated namespace.

## CI wiring — an ASSIGNED item (jack-architect owns `.gitlab-ci.yml`)

Requested wiring. **The artifact is the binary source** — since !278 the release tarball bundles the
pinned `sage-gui`, so the gate tests **what we ship**, not something compiled for the test:

```yaml
kanban-e2e-gate:
  image: rust:1-bookworm
  stage: build
  needs: [build]
  before_script: []
  script:
    - ART=$(ls dist/jack-*-linux-x64.tar.gz | head -1)
    - D=$(mktemp -d) && tar -xzf "$ART" -C "$D"
    - env -i PATH=/usr/bin:/bin HOME=/tmp "$D/install.sh" --prefix /tmp/jack-e2e
    - export JACK_BIN=/tmp/jack-e2e/bin/jack JACK_SAGE_BIN=/tmp/jack-e2e/bin/sage-gui
    - bash conformance/gates/kanban-e2e/run.sh --self-test
    - bash conformance/gates/kanban-e2e/run.sh --e2e
```

**No `changes:` rule** — deliberately, matching `gate-wiring` and `kanban-node-gate`. A `changes:`
rule is one more thing that can be narrowed later until the job stops running, which is how #194
happened. (If the gate proves too slow for every pipeline, bring a MEASUREMENT and decide together;
do not guess a rule.) The job goes **RED with a named reason** when `sage-gui` is absent or the node
will not come up — it never skips to a green (a silent skip reading as a pass would be a second #193
inside the gate meant to catch #193s).

Adding this directory makes the `gate-wiring` meta-gate (#194) go **RED** until the job above is
added — by design: a gate that nothing runs is the defect that meta-gate exists to deny.
