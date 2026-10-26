# Provenance — sage — #322 the board 403 is Jack's identity co-location

**Observation (live session, bundle `507e22357`, and verified read-only on Jack's own node).** The
board read failed with HTTP 403 `CEREBRUM Root cannot use the open-task agent API` /
`Root is not an agent`, and `POST /v1/agent/register` was refused with `CEREBRUM Root cannot
register or update an ordinary agent identity`.

**What the identity actually is.** Jack signs with `<SAGE_HOME>/agent.key` (derived public id
`1adbefc9…`). On Jack's own node that id is `network_agents.genesis-admin` (`role = admin`), the
ordinary `agents` table has zero rows, and all committed memories carry
`memories.submitting_agent = 1adbefc9…`. The node is behaving correctly; the defect is that Jack
spawned its node with only `SAGE_HOME`, so the node's generated `config.yaml` resolved
`agent_key_file` to the same file Jack signs with. Jack also never called the observed
`POST /v1/agent/register` (present in `conformance/fixtures/beast/sage-recall-wire.json`).

**Behaviour now.** On a node that has **not** been initialized (`<SAGE_HOME>/config.yaml` absent),
Jack passes `SAGE_IDENTITY_PATH=<SAGE_HOME>/node-identity.key` to `sage-gui serve`, so the node owns
its genesis identity and the user's one signing key stays an ordinary agent (operator ruling #238,
"one key per user", is unchanged — no second user key is minted). An initialized node is never
re-spawned under a different identity path, because its genesis is already fixed; it keeps its
identity and gets the classified diagnostic below.

`HttpSageTransport::register_agent` calls the observed `POST /v1/agent/register`
(`{"name": …}`), signed like every other call, and classifies the answer:
`202`/`200`/`201`/`409` → `Enrolled`; the node's `403` `root-not-agent` body → `RootIdentity`; any
other answer → `Rejected { status, detail }` with the node's own body quoted. Registration is
best effort and runs once per process: it decides whether the **board** is usable and never takes
the recall/write path down with it.

**Diagnostics are classified, not shouted.** Four states stay distinguishable, because "the board
does not work" has four different remedies: enrolled (silent); **Root** (identity separation at
node creation — never a retry); **explicit rejection** (the node's status and body, e.g. pending
review); **unreachable** (the transport is already `Broken` and names the address, so it cannot be
confused with Root). The warning prints the derived id prefix only — never the key or its path.

**Graded by.** `crates/jack-sage/tests/wire.rs`
`register_agent_accepts_the_observed_202_and_a_repeat_409`,
`register_agent_classifies_the_root_refusal_by_its_error_body`,
`register_agent_keeps_a_non_root_403_as_its_own_rejection` — each drives a scripted `POST
/v1/agent/register` and asserts the classification; and `crates/jack-cli/src/sage_node.rs`
`a_fresh_home_gives_the_node_its_own_identity`,
`an_initialized_home_keeps_the_identity_it_was_created_with` — asserted on the built spawn command,
not by starting a node.

**Not this row.** An **existing** node whose genesis admin is already the user key cannot be fixed
in place. Re-attribution through export → re-init → import is a migration against live data and is
**AWAITING OPERATOR**; the open measurement is whether the vault import preserves
`submitting_agent`, since preserving the old admin id would clear the 403 while leaving the board
owned by an identity Jack no longer signs as.
