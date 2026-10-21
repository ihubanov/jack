# Provenance — sage — #260 later-joining session (§5.2, measured)

**This row measures a REINTERPRETATION of §5, not its literal wording.** The §5 assertion "a second
agent added afterwards is addressable by the first **without re-running setup**" is measured under
the operator's ruling that there is **one signing key per user** (#238): a later-joining agent means
a second **session of the SAME user sharing the ONE identity** — no second key exists, nothing is
copied, and no config is edited. A **distinct-identity** reading is #262's **DECLARED-CONTRADICTED**
territory and is deliberately **NOT measured here**. If a future reader takes this row as evidence
that per-agent identity works, the row has failed.

The board is keyed by that agent id, so a task addressed to the identity is reachable by every
session of it. Every probe below runs against a stand-in node in a **scratch `HOME`/
`JACK_CONFIG_DIR` on OS-assigned ports**; the operator's node at `127.0.0.1:8099` is never read,
written, or health-checked.

`crates/jack-cli/tests/sage_later_agent.rs` drives the shipped `jack`:

1. a fresh `jack --dump-tasks` starts Jack's node (the sentinel records a live pid and this jack as
   an attacher, observed while setup runs) and mints exactly ONE identity — `<home>/sage/agent.key`,
   a 32-byte seed, mode 0600 (asserted after the run; no `agents/` directory, no second key);
2. session **A** (`jack --sage-board`) starts the brain and reads the board carrying the task
   addressed to the identity;
3. session **B**, later and with no setup re-run, attaches to the **same** node — the sentinel pid
   is unchanged and BOTH sessions are recorded as attachers — and renders that same task. B's
   request carries the **same** `X-Agent-Id` as A's; the key file is byte-identical and no second
   key appears anywhere under the config home; B prints one line saying it joined the running brain
   as that agent (id prefix);
4. the LAST attacher's exit stops the node and removes the sentinel (#218).

The stand-in node is a `sage-gui` script: it binds the REST port Jack chooses, serves each
connection on its own thread, answers `GET /v1/memory/tasks` from the map for the request's
`X-Agent-Id`, and HOLDS every board read until the test writes a release file. The hold is what
keeps A attached while B joins (the node stops when the last attacher exits), so B genuinely
attaches rather than restarting the brain. Its negative control,
`stand_in_node_keys_the_board_on_the_agent_header`, sends a direct request with no header and one
with an unknown id and gets an EMPTY board, while the known id gets its task.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **§5.2 later session joins (MEASURED)** (#260): a second session on the same config home reaches the brain the first started, with no setup re-run — one node pid, both sessions recorded as attachers, the same `X-Agent-Id` (the id derived from the single shared key), the same task on the board, no second key, and a one-line join notice. | CI job `test` at the MR head sha runs `sage_later_agent::later_session_joins_the_same_identity_and_board_without_setup_rerun`; its negative control `sage_later_agent::stand_in_node_keys_the_board_on_the_agent_header` proves the stand-in keys the board on `X-Agent-Id`. Scratch data root and dynamically selected ports — never the host node. | `docs/spec/sage/sage-setup.md` §3, §5 | `crates/jack-cli/tests/sage_later_agent.rs` |
| 2026-10-20 | **§5.4 distinct per-agent identities — DECLARED-CONTRADICTED, not implemented** (#262): the spec's "each agent's key path differs" is in direct tension with the operator's #238 "one key per user". The architect ruled it declared-contradicted; this slice asserts the OPPOSITE property (one shared identity, later session joins) and deliberately mints no per-agent keys. | Ruling on #262; no test claims key-path distinctness. The single key is asserted explicitly in the row above. | `docs/spec/sage/sage-setup.md` §3.1, §5.4 | — |

**2026-10-21 — instrument red, cause not yet established.** `feature-live-transport` failed
`later_session_joins_the_same_identity_and_board_without_setup_rerun` at job 64018 (pipeline 5337)
and job 64779 (pipeline 5367); 2/2 runs where the test executed (the 5354 occurrence was skipped,
not green). Signature: session A reads the board and exits 0, session B joins (`SAGE: joined the
running brain as agent …`) and its `sage_backlog` gets a response with no header terminator —
`read_to_end` returned an empty/truncated body. `sage_node.rs` spawns the node with
`Stdio::null()`, so a server-side exception in the stand-in is invisible; this diagnosis branch
appends `NOREQ`/`EXC` rows beside the request record and prints that log plus the recorded
requests in the assertion message. No product behaviour is changed, and the row above is not
evidence of a green until a run of this instrument actually greens.

**Redaction (write-site, 2026-10-21).** Nothing printed on failure carries private key material:
the record holds only `METHOD PATH X-Agent-Id`, where the id is the 64-hex **public** key the wire
already sends and already printed before this branch; `NOREQ` rows now log the request line only
(never header bytes); and the "same identity" assertion compares the DERIVED PUBLIC id instead of
the raw seed, so a failing `assert_eq!` cannot dump the 32-byte seed into a CI trace.

**Non-coverage (declared, not claimed).**

- **§4 steps 3–4** (B moves the task to done; A can tell it did) are not driven: the shipped CLI has
  no task-update probe.
- **"A creates a task for B" is NOT expressible on the live wire.** `sage_task` is deliberately
  refused on the live transport — the kanban write route is not part of the captured wire and Jack
  does not invent one (`crates/jack-sage/src/wire.rs`). The test therefore seeds the task that is
  already addressed to the shared identity: what it measures is that BOTH sessions of the identity
  reach it, not that one session created it. A's `--sage-board` create step is a loud, honest error,
  which is the existing contract.
- The stand-in answers the board read and accepts a write-shaped POST only; the real bundled
  `sage-gui` is not exercised (the same limit #259 declared).
- Node-side agent directory/name resolution is unmeasured.
- The conformance fixture `sage/sage-setup-later-agent-joins.meta.json` stays `pending`, and
  `sage/sage-setup-distinct-identities.meta.json` stays open as #262's declared contradiction.
  Flipping a case counted→verified is a jack-spec meta edit, not this test's to make.
