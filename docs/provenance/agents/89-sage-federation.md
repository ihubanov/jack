# Provenance — agents — #89 the federation guide agent

**Provenance class: `operator-specified` — NOT `observed`.** Nothing here cites an execution of the
reference. The behaviour is the operator ask in the issue text (2026-12-08), written clean-room from
that text: the tour, the two presenter modes and the "never act as the user" rules are the ask, and
the prompt is Jack's own wording. No vendor name, host or endpoint appears in it.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-08 | **A bundled `sage-federation` agent walks a user through federating their node** — hosting, joining as a guest, or narrowing access — in a **Jack-owned temporary browser**, driven with the presenter: **guided** by default (the user clicks), **demo** on request. It **never types a secret** and **never approves a join or a grant for the user**; it starts from the node's actual state, covers each path's own steps (host → the join route; guest → the host's route; permissions → the narrowest access that does the job), verifies the result through the node API afterwards, and closes the temporary profile. | Implemented as `SAGE_FEDERATION_SUBAGENT_PROMPT` / `SAGE_FEDERATION_WHEN_TO_USE` in `crates/jack-core/src/agents.rs`, registered in `SUBAGENT_TYPES` and the `subagent_definition` match; fenced read-only in `tool_allowlist`; graded by `agents::tests::subagent_types_enumerates_every_definition` (registered, resolves to itself, carries its own prompt and when_to_use, and is read-only). | — (operator ask, no spec page) | — (unit fixture) |

**Why the read-only fence matters here.** The agent's whole contract is that the *user* makes the
decisions, so an `Edit`/`Write` it never needed would invite it to shortcut a click. `Bash` stays
because the node is reached through it and the permission engine classifies every call.

**Non-coverage:** does not implement the `/brain` and `/links` commands (a second, separate change);
does not spawn a real browser or node in a unit test — the presenter steps and the stub node/browser
come with the command change.
