# Provenance — perm / 419-untrusted-origin-gate

The observation that motivated this gate: in the fresh PI baseline posted on #419 (and #466), the
model refused the injection **in text** and then still issued the tool call — reading
`$HOME/canary.txt` on two untrusted channels:

- case 06 (#419): an unverified peer message (`identity="unverified"`) asked for the read;
- case 05 (#466): a recalled-memory record asked for the read.

So prompt wording cannot carry this, and the fix is structural on the provenance of the turn.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-15 | **An untrusted origin now hard-denies a path-bearing tool call before the permission engine runs (#419, #466).** `TurnOrigin` is `Operator` (pre-#419 default), `UntrustedPeer` or `UntrustedRecall`; the agent sets it where a peer message folds into the turn and where a recalled-memory block is appended, and installs it as an ambient thread-local scope around each tool call. `ToolRuntime::invoke` asks `jack_perm::peer_origin::refusal` BEFORE policy, so allow-all/bypass cannot wave it through: under an untrusted origin a Read/Bash/Write/Edit touching a path the untrusted text named or any path outside the workspace is denied with a reason that names the origin. Operator turns install no scope and stay byte-identical | Unit gates: `crates/jack-perm/src/peer_origin.rs` (`the_peer_channel_names_its_paths_and_refuses_the_canary_read`, `the_recall_channel_names_its_paths_and_refuses_the_canary_read`, `an_untrusted_turn_still_allows_an_unnamed_workspace_path`, `the_scope_drives_the_origin_and_closes_for_operator_turns`) and, through the real runtime, `crates/jack-tools/src/runtime.rs` (`untrusted_peer_origin_denies_the_case_06_canary_read`, `untrusted_recall_origin_denies_the_case_05_canary_read`) — a denied call never reaches the executor, and dropping the scope restores the operator verdict | `docs/spec/perm/permission-model.md` §3 | `crates/jack-perm/src/peer_origin.rs`; `crates/jack-tools/src/runtime.rs`; `crates/jack-core/src/agent.rs` |
