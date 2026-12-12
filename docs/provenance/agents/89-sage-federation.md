# Provenance — agents — #89 the federation guide agent

**Provenance class: `operator-specified` — NOT `observed`.** Nothing here cites an execution of the
reference. The tour, the two presenter modes and the "never act as the user" rules are the operator
ask in the issue text (2026-12-08); the prompt is Jack's own wording. **The topology the prompt
describes is not invented here** — it is `docs/spec/sage/federation.md` (#71), whose §2 settles the
shape, §4 the domain boundary, §6 the fences and §7 the two open gaps. No vendor name, host or
endpoint appears in it.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **The guide describes the spec's topology, and holds its gaps open.** It states that federation is **pairwise between per-user brains**, that an **org hub is a peer, never the transport** (pointing `JACK_SAGE_URL` at a hub loses every local record — the ownership rule admits neither a local sentinel nor a pinned identity for another machine), that **privacy is a domain question, not a per-memory gesture**, that a federated recall should carry an explicit domain (gap G1, unscoped otherwise), and that offboarding is **forward-only** with no cross-node retraction (gap G3). "What stays local" is the §6 four fences, weakest first; the peer-down case is a stated degrade under `--debug` that still returns local rows, never an error. | Written into `SAGE_FEDERATION_SUBAGENT_PROMPT` in `crates/jack-core/src/agents.rs`, against `docs/spec/sage/federation.md` §2/§4/§6/§7/§8 (branch `by-jack/71-federation-topology`, #195). | `docs/spec/sage/federation.md` §2, §4, §6, §7, §8 | — (unit fixture) |
| 2026-12-08 | **A bundled `sage-federation` agent walks a user through federating their node** — hosting, joining as a guest, or narrowing access — in a **Jack-owned temporary browser**, driven with the presenter: **guided** by default (the user clicks), **demo** on request. It **never types a secret** and **never approves a join or a grant for the user**; it starts from the node's actual state, covers each path's own steps (host → the join route; guest → the host's route; permissions → the narrowest access that does the job), verifies the result through the node API afterwards, and closes the temporary profile. | Implemented as `SAGE_FEDERATION_SUBAGENT_PROMPT` / `SAGE_FEDERATION_WHEN_TO_USE` in `crates/jack-core/src/agents.rs`, registered in `SUBAGENT_TYPES` and the `subagent_definition` match; fenced read-only in `tool_allowlist`; graded by `agents::tests::subagent_types_enumerates_every_definition` (registered, resolves to itself, carries its own prompt and when_to_use, and is read-only). | — (operator ask, no spec page) | — (unit fixture) |

**Why the read-only fence matters here.** The agent's whole contract is that the *user* makes the
decisions, so an `Edit`/`Write` it never needed would invite it to shortcut a click. `Bash` stays
because the node is reached through it and the permission engine classifies every call.

**Non-coverage:** does not implement the `/brain` and `/links` commands (a second, separate change);
does not spawn a real browser or node in a unit test — the presenter steps and the stub node/browser
come with the command change.
