# Provenance — core — #390: the verification child runs behind its own Bash engine

**Jack's own design; no reference behavior was observed.** #390 measured that the `verification`
type could not run a check: it is classified read-only (`is_read_only_subagent`), so a spawn was
wrapped in `ReadOnlyBashEngine` — the `Explore` / `Plan` fence — which refuses a command word
containing `/`, does not list `bash` or `cargo`, and treats any `>` as a write. The type whose own
prompt says "reading is not verification. Run it." could therefore read the tree and nothing else.
`crates/jack-perm/src/verification.rs` (landed in !972) carries the specialised engine; this change
is the **wire** that reaches it.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-30 | **The `verification` child is dispatched behind `VerificationBashEngine`; every other read-only child keeps `ReadOnlyBashEngine`.** `ChildFactory::build` selects the engine by the spawn's type — an exact match on the built-in name `verification` (a built-in type name can never be shadowed by a `--plugin-dir` payload, so the match is the whole rule). The verifier may then run a workspace script by path, the build/test toolchain, and a script handed to a shell, while privilege escalation, package installs, version-control writes and project writes stay refused with a reason naming the family. The decorator order is unchanged: `NoNestedJackEngine` remains outermost for every child (#394). | Implemented in `crates/jack-cli/src/subagents.rs` (`ChildAgentFactory::build`); graded at the child seam by `subagents::tests::verification_child_runs_a_gate_script_but_still_cannot_write`, which asserts a gate script's marker appears for `verification`, does **not** appear for `Explore` (the same script, same workspace, type differs — so the reach is the type's, not a widening of the shared read-only list), and that a redirect into the tree is still refused for `verification`. The engine's own direction tests are in `jack_perm::verification::tests`. | `docs/AGENTIC_HARNESS_SPEC.md` §2 (delegation), §11.3 | — (unit fixture; no reference behavior reproduced) |

**Non-coverage:** does not measure that a live lead now spawns `verification`, or that a live
verifier picks a useful command; both need a lane measurement on a real task. Network egress is not
policed by this engine (documented in `jack-perm/src/verification.rs`); an unrecognised command
fails closed, which is a best-effort syntactic guard and not a kernel boundary.
