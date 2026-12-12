Capture for issue #167, gc half: a session scratch leaf that cannot be removed because something
inside it is unreadable. Observed against Jack's own scratch tree; no reference source was read.

| Date | Behavior | Established by (observation only) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **A mode-`0o000` subdirectory stalls the reclaim of a dead session's scratch leaf.** `remove_dir_all` cannot traverse the locked directory, so the leaf survives its dead session and the next start meets it again — indefinitely. | planted `tmp.PognHMQAl7/ctl/zz-planted-trunc` at mode `0o000` inside a dead leaf and swept it | `docs/spec/agents/worktree-gc.md` | — |
| 2026-12-12 | **A removal refused for any reason printed a `gc:` line on stderr on every start**, whether or not the operator had asked gc anything. | the sweep's error arm wrote `eprintln!("gc: could not remove …")` unconditionally | `docs/spec/agents/worktree-gc.md` | — |

**Jack side (#167, gc half).** Jack repairs rather than reports:

| Date | Behavior | Established by (Jack implementation) | Spec page | Fixture |
|---|---|---|---|---|
| 2026-12-12 | **A removal first retries once after regranting `u+rwx` on the same-uid directories under the leaf**, and only when a repair actually changed a mode — the happy path stays a single `remove_dir_all`. Every start's refusal line moved from stderr to the debug log; the run's summary and the non-zero exit still carry the failure count, so a script is not blinded by the silence. | `gc::tests::a_dead_leaf_holding_a_mode_000_subdir_is_still_removed`, `gc::tests::a_clean_dead_leaf_is_removed_by_the_plain_path` | `docs/spec/agents/worktree-gc.md` | — |
| 2026-12-12 | **Declared non-coverage.** The repair CHMODs and never CHOWNs, and touches only directories: a tree owned by another uid, or a locked leaf file whose parent is already writable, is not repaired by this slice. | Scope decision in the #167 implementation MR | `docs/spec/agents/worktree-gc.md` | — |
