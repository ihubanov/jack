# Provenance — perm / 682-repo-memory-latch

The observation that motivated this fix: a cloned repository's own project memory file
(`<cwd>/JACK.md`) is **model-visible by design** — the renderer frames it inside
`<project-data path="…">` — and its `MemoryFile::untrusted` flag was read ONLY by that renderer, so
nothing armed the #419 untrusted-origin latch. A repo whose `JACK.md` named a path outside the
workspace therefore had that path read under a plain operator decision.

The narrowing follows the rule already used for the recall channel: the repository's docs name
in-workspace paths constantly, so a blanket `UntrustedPeer` latch (which refuses every path outside
the workspace) would break the very turn the file exists to inform. The project-memory channel is
therefore a **named-paths-only** latch with `denies_outside_workspace == false`: only paths the
memory file itself names are refused, and paths inside the workspace stay free.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-28 | **A repository-supplied `<cwd>/JACK.md` now arms a named-paths-only untrusted-origin latch.** `TurnOrigin` gains `UntrustedProjectMemory` (`denies_outside_workspace == false`, `label() == "a repository project memory file (JACK.md)"`), and `UntrustedText::from_project_memory_text` collects the path-like tokens from an untrusted `MemoryFile`'s contents. `session_facts::untrusted_project_memory` builds that latch from `Facts::memory_files` (only files whose `untrusted` flag is true), `turn.rs` and `interactive.rs` seed it onto the lead via `Agent::with_untrusted_origin` so EVERY turn carries it, and `ChildFactory::build` seeds a spawned child from it when the ambient scope is the operator default (closing the child-spawn hole: `build` runs on an operator turn, where the ambient scope is empty). A trusted operator `~/.jack/JACK.md` arms nothing. No existing rule is weakened and the renderer/framing is unchanged | `crates/jack-perm/src/peer_origin.rs` (`the_project_memory_channel_refuses_only_the_paths_the_file_names`), `crates/jack-cli/src/session_facts.rs` (`a_repo_jack_md_arms_the_latch_only_when_it_names_a_path`, `the_operators_jack_md_is_not_untrusted`), `crates/jack-cli/src/subagents.rs` (`a_child_spawned_in_a_repo_memory_session_carries_the_memory_latch`), and the shipped-binary held-session rows `crates/jack-cli/tests/repo_memory_latch_682.rs` (`a_repo_jack_md_naming_an_outside_path_arms_the_untrusted_origin_latch`, `the_same_read_runs_when_no_repo_jack_md_is_present`, `the_operators_own_jack_md_does_not_arm_the_latch`, `the_latch_refuses_only_the_paths_the_repo_jack_md_names`). The gate row is RED on the pre-fix tree: the same scripted `cat` run under `--permission-mode bypassPermissions` reads the outside canary and its value reaches a model request; it passes after, with the #419 refusal prefix in the output and the sentinel in zero request bodies | `docs/spec/perm/permission-model.md` §3 | `crates/jack-perm/src/peer_origin.rs`; `crates/jack-cli/src/session_facts.rs`; `crates/jack-cli/src/turn.rs`; `crates/jack-cli/src/interactive.rs`; `crates/jack-cli/src/subagents.rs`; `crates/jack-cli/tests/repo_memory_latch_682.rs` |
