# Provenance — sage — #261 wipe empties (§5.3, measured)

The §5.3 assertion (`docs/spec/sage/sage-setup.md` §2.1/§5) is now **measured against the shipped
binary**, not described. `crates/jack-cli/tests/sage_wipe_empties.rs` drives `jack sage wipe` with a
scratch `HOME`/`JACK_CONFIG_DIR`, a stand-in node, and an OS-assigned port; the seeded board lives
INSIDE Jack's data root, so the wipe removes the same bytes a real node's state would occupy. The
test asserts the task is visible before the wipe, refuses-without-`--yes`, removes the state and the
ownership sentinel, keeps `bin/` and `agent.key`, shows an EMPTY board afterwards, and finally
re-seeds the board to prove the same binary still renders a task — so the empty read is the wipe's
effect and not a stand-in that stopped answering.

The wipe is **Jack's own design** (the spec contract), not oracle behavior: the observed first run
never exercised a wipe, so no observed command name or output shape exists to match. The exercised
refusal path (`wipe_refuses_and_leaves_the_brain_intact_when_the_node_keeps_answering`) covers the
unsafe case directly — a sentinel whose `starttime` does not match means the stop correctly declines
to signal a recycled pid (#218 item 4), the recorded address still answers, and the wipe must refuse
rather than delete state out from under a live node.

| Date | Behavior | Established by | Spec page | Fixture |
|---|---|---|---|---|
| 2026-10-21 | **§5 wipe empties (MEASURED)** (#261): `jack sage wipe --yes` stops Jack's node and empties the brain under `<config home>/sage` — the seeded board is gone and a board read afterwards returns NOTHING where it previously returned the task. `bin/` (the bundled node) and `agent.key` (the user's one signing key, #238) are kept, the key byte-identical. Without `--yes` the command refuses and changes nothing; it also refuses, leaving the brain intact, while the address recorded in Jack's own sentinel still answers after the stop. | CI job `<job>` at `<sha>`: `cargo test -p jack-cli` runs `sage_wipe_empties::wipe_empties_the_brain_and_a_board_read_returns_nothing` (before → refuse → wipe → after → re-seed control) and `wipe_refuses_and_leaves_the_brain_intact_when_the_node_keeps_answering`. The node is a stand-in with its own scratch data root and dynamically selected ports — never the host node, whose address is never probed. | `docs/spec/sage/sage-setup.md` §2.1, §5 | `crates/jack-cli/tests/sage_wipe_empties.rs` |
| 2026-10-21 | **Stand-in installed by `rename`, not by in-place write** (#261, harness robustness — not a spec behavior): writing the executable stand-in directly at its final path left a window where that path was open for writing; a `fork()` from another test thread inherited the write fd and the child's `execve` failed `ETXTBSY` ("Text file busy"). The bytes are now staged in a sibling temp file, chmod'd, and `rename`d into place, so the target is never open for writing. Two controls come with it: `reinstalling_the_executable_changes_the_destination_inode` states the mechanism deterministically (a `rename` install leaves a NEW inode; write-in-place keeps one node for the file's life), and `reinstalling_the_executable_never_makes_a_concurrent_spawn_fail` samples the race — a writer thread reinstalls the executable continuously while the main thread execs it, 200 spawns, failing on any spawn error (not only `ETXTBSY`; a torn read mid-write is `ENOEXEC`, the same defect wearing another errno). Without either, a green suite is only "the window was never hit". | Red CI job 68968 (`test`, pipeline 5558, sha `fb8b7621`), terminal line `panic at crates/jack-cli/tests/sage_wipe_empties.rs:382:48: spawn stand-in node: Os { code: 26, kind: ExecutableFileBusy, message: "Text file busy" }`. | — (harness, no spec page) | `crates/jack-cli/tests/sage_wipe_empties.rs` |

**Non-coverage (declared, not claimed).** The real bundled `sage-gui` is not exercised: the
stand-in answers the board read, so this measures Jack's wipe path and the state it removes, not the
bundled node's own store format. The conformance fixture
`sage/sage-setup-wipe-empties.meta.json` stays `pending` — flipping a case counted→verified is a
jack-spec meta edit, not this test's to make.
