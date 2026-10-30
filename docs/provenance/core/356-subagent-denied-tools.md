# Provenance — core — #356: a spawned child inherits the session's disallowed/denied tools

Observation-backed provenance for the #356 fix. Evidence rev is **`1135b70e`**, the code commit on
this branch; every cite below is written as `path:LINE @ 1135b70e` and resolves at that rev. Base:
`origin/main` **`7c4babbe`**, this branch's merge-base. The merge sha is **pending** (the MR is not
merged).

Observed behaviour, from the issue's own field report (found reviewing !813 at `a4ea1740`): a spawned
sub-agent rebuilt its tool set from `jack_tools::default_set()`, so neither the launch's
`--disallowed-tools` removal nor its `JACK_PERM_DENY` rule reached the child. `--disallowedTools
Bash` left `Bash` in the child's request **and** ran it; `JACK_PERM_DENY=Bash` left `Bash` in the
child's request (dispatch refused only because the child inherited the lead's permission engine).
The mechanism is Jack's own design (a rebuilt set plus a runner that omitted the lead's `DenyRunner`);
no reference execution produced a row here.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **A spawned child never regains a tool the session removed or denied: both `--disallowed-tools X` and `JACK_PERM_DENY=X` leave `X` out of the child's advertised request AND refuse `X` at the child's dispatch, for a non-read-only and a read-only type.** The launch's ONE decision value `toolsel::DeniedTools` (`crates/jack-cli/src/toolsel.rs:89 @ 1135b70e`) is threaded into `ChildFactory` (`crates/jack-cli/src/subagents.rs:214 @ 1135b70e`). `ChildAgentFactory::build` unions the type allowlist with both deny halves (`crates/jack-cli/src/subagents.rs:251-252 @ 1135b70e`) and applies them to the child's set, so the advertised definitions omit them; it then wraps the child's `PermittedRunner` in the same OUTERMOST `DenyRunner` the lead uses (`crates/jack-cli/src/subagents.rs:280 @ 1135b70e`), so dispatch answers a removal exactly like an unregistered tool (`No such tool available: <name>`, `crates/jack-cli/src/toolsel.rs:153 @ 1135b70e`) and a `JACK_PERM_DENY` name with the engine's identical rule text (`env_deny_reason`, `crates/jack-cli/src/toolsel.rs:74 @ 1135b70e`). Both live call sites pass the session's resolved value — the `-p` turn (`crates/jack-cli/src/turn.rs:1227 @ 1135b70e`) and the interactive launch (`crates/jack-cli/src/interactive.rs:751 @ 1135b70e`). **Lead-vs-child resolution:** the LEAD keeps a `JACK_PERM_DENY` tool advertised (a permission rule, #348) so a call yields the rule text; the CHILD additionally omits it from the advertised surface, because a child is a fresh request a model can be steered to call and is therefore never offered a tool the session denied. Dispatch still answers with the identical reason (`env_denied`, `crates/jack-cli/src/toolsel.rs:139 @ 1135b70e`). | Child-seam tests through the real `Agent` dispatch: `a_disallowed_tool_is_absent_and_refused_in_both_child_types` (`crates/jack-cli/src/subagents.rs:660 @ 1135b70e`) asserts, for `general-purpose` and `Explore`, that the request's `tools` omits `Bash` and the recorded tool result carries `No such tool available: Bash`; its control run with no launch denial still advertises `Bash`, so the absence is a real removal, not a vacuum. `an_env_denied_tool_is_absent_and_refused_in_both_child_types` (`crates/jack-cli/src/subagents.rs:695 @ 1135b70e`) asserts the same omission and the engine's rule text for the `JACK_PERM_DENY` half, for both types. Both drive a scripted provider that asks for `Bash` and read the child's actual request and transcript. Execution evidence **pending** at this rev: the branch pipeline measures the union, and this row is updated by the MR report when it terminals. | `docs/spec/core/cli-surface.md` §3 (permission modes: bypass short-circuits every rule; the removal is a surface edit, not a rule) | — (no reference behaviour reproduced; Jack design) |

**Non-coverage / declared limits.** (1) The child is stricter than the lead for the `JACK_PERM_DENY`
half by design: the lead advertises a denied tool to emit the rule text on a call, while a child is
not offered it — both still refuse at dispatch with the same reason, so one denial never reads two
ways. (2) The removal is a launch-time surface edit, read once at spawn; a tool registered under a
new name after the child is built is not in its set and is not refused, which is what the flag's
contract says. (3) The `-p` and interactive paths both thread the launch's resolved `DeniedTools`;
the interactive LIVE bypass (`shift+tab`) is a lead-only, one-way widening of the environment half
and is not propagated to a child built before/after a toggle — a child inherits the launch decision.
(4) The child's `DenyRunner` carries no MCP-shaped blocks/transcript, so a refused call is a plain
error tool result — the same shape the lead's refusals already produced.
