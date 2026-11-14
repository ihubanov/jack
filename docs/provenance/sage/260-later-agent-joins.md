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
`X-Agent-Id`, and HOLDS the enrollment RPC and every board read until the test writes a release
file. The hold is what keeps A attached while B joins (the node stops when the last attacher
exits), so B genuinely attaches rather than restarting the brain.

**2026-11-02 — the hold moved to enrollment, because #436 made the board local.** After the local
task store landed, a session's only node call is its enrollment (`POST /v1/agent/register`); the
board is read from `<config>/tasks/local-tasks.json`. The stand-in still held only the board GET,
so A and B both completed within the test's 20 ms poll and the sentinel never showed two live
attachers: the mac census job reported the `later` suite red on pipelines 8244 and 8245
(`test-macos-census` job 153568: `CENSUS-VERDICT some-suite-red (fail=1 unmeasured=0)`, suite
`later` rc=101), the child gone with `ExitStatus(0)` and `last sentinel: Some((<pid>, 1))`. The
remedy is the harness's, not the product's: the stand-in now holds the enrollment as well — it
happens after the attacher claim, so both sessions stay visible for the assertion. Its negative control,
`stand_in_node_keys_the_board_on_the_agent_header`, sends a direct request with no header and one
with an unknown id and gets an EMPTY board, while the known id gets its task.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-20 | **§5.2 later session joins (MEASURED)** (#260): a second session on the same config home reaches the brain the first started, with no setup re-run — one node pid, both sessions recorded as attachers, the same `X-Agent-Id` (the id derived from the single shared key), the same task on the board, no second key, and a one-line join notice. | CI job `test` at the MR head sha runs `sage_later_agent::later_session_joins_the_same_identity_and_board_without_setup_rerun`; its negative control `sage_later_agent::stand_in_node_keys_the_board_on_the_agent_header` proves the stand-in keys the board on `X-Agent-Id`. Scratch data root and dynamically selected ports — never the host node. | `docs/spec/sage/sage-setup.md` §3, §5 | `crates/jack-cli/tests/sage_later_agent.rs` |
| 2026-10-20 | **§5.4 distinct per-agent identities — DECLARED-CONTRADICTED, not implemented** (#262): the spec's "each agent's key path differs" is in direct tension with the operator's #238 "one key per user". The architect ruled it declared-contradicted; this slice asserts the OPPOSITE property (one shared identity, later session joins) and deliberately mints no per-agent keys. | Ruling on #262; no test claims key-path distinctness. The single key is asserted explicitly in the row above. | `docs/spec/sage/sage-setup.md` §3.1, §5.4 | — |
| 2026-11-11 | **§5.2 a lane is TOLD when the node holds another name (IMPLEMENTED)** (#260): under one key per user a lane launched as `jack-dev` asks to register as `jack-dev`, but the name is bound at first registration, so the node accepts it **as `jack`**. Until this row every `200/201/202/409` classified as `Registered` without comparing the echoed `registered_name` (which had no reader under `crates/`), so "registered as jack-dev" and "silently still jack" were the same output. `Enrollment::NameMismatch { requested, registered }` is now its own outcome — accepted, NOT refused — surfaced once by `enrollment_warning` and never swallowed by the pre-activation grace arm, because a write-once name does not change when app-v24 activates. | `crates/jack-sage/src/wire.rs` `egress_tests::an_accepted_enrollment_under_a_different_name_is_a_mismatch` at the MR head sha (CI job `test`) covers all four accepted statuses plus three controls — matching name, absent `registered_name`, whitespace-only — so it cannot pass by classifying every 2xx as a mismatch; `crates/jack-cli/src/sage.rs` `a_lane_enrolled_under_another_name_is_told_it_is_not_addressable_as_itself` asserts the line names both names and the agent id, reads as accepted, and survives grace. Pure-function tests; no node needed. | `docs/spec/sage/sage-later-agent-addressability.md` §3 | `crates/jack-sage/src/wire.rs`, `crates/jack-cli/src/sage.rs` |
| 2026-11-11 | **§5.2 contract WRITTEN; the per-lane partition is NOT implemented** (#260): `docs/spec/sage/sage-later-agent-addressability.md` states which axis carries each guarantee. A distinct SAGE principal for a later agent is **impossible** under the ruling — `agent_id` *is* the signing key and there is one key — so that reading is non-coverage, not an obligation. Addressability lives on the peer bus (keyed by pid, `agentId` deliberately `None`) and, once partitioned, on the local board. #148 §4 steps 1-3 stay **unmet**: `TaskRow`/`create()` stamp no owner and `list()` filters only by `domain`, so a shared board fails to separate two lanes. | No test claims §4 steps 1-3; the page records them as non-coverage rather than describing current behaviour as passing. The peer-bus claims are read from `crates/jack-peer/src/registry.rs` and `crates/jack-cli/src/peer.rs`, not executed here. | `docs/spec/sage/sage-later-agent-addressability.md` §1, §4, §5, §6 | — |

**2026-10-21 — red cause ESTABLISHED: a product defect, not the instrument.** The
`later_session_…` test failed deterministically at jobs 64018 (pipeline 5337), 64779 (pipeline 5367)
and 65571 (`fe4bff67`, pipeline 5404). The instrumented run at 65571 shows the stand-in's log
carrying only the expected `NOREQ` liveness rows (no `EXC`), while the request record holds BOTH
GETs: B's board read reached the server, and the process then vanished without answering it. Cause:
`sage_node.rs` armed `PR_SET_PDEATHSIG` on the node, and the kernel delivers that signal when the
parent *thread* terminates for **any** reason — a clean exit included. Session A — the session that
SPAWNED the node — exits after its own read, so the node died under session B even though
`detach_on_exit` had deliberately kept it for the still-live attacher (#218). The kernel behaviour
was measured directly (a child with `PDEATHSIG=SIGTERM` is dead within 1 s of a normal parent exit).
Fix in this MR: the death signal is removed and the node's lifetime is the attacher SET (#218) — a
`SIGKILL`ed Jack's claim ages out, and the next attacher takes the same node and stops it on its own
exit as the last one; `crates/jack-cli/tests/sage_node_signal.rs`
(`sigkill_leaves_the_node_for_the_next_attacher`) asserts that contract — including a BOUNDED
reclaim (10 s from the next attach, asserted, not "eventually") — and `later_session_joins_…`
exercises it end to end. Between a `SIGKILL` of the starting session and the next attach there is
an ORPHAN WINDOW: a node with no live attacher and a sentinel pointing at it; the two gates that
read `jack-node.json` after jack exits (kanban-e2e, sage-url-ownership) are outside the covered
case in that window. **This row is not evidence of a green until a CI
run of the fixed tree actually greens it.**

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
