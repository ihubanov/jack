# #178 — the fake herdr is installed through a child, not written in place

**The observation.** Post-merge main pipeline `6157` at `2b1a41f0`, job `83893` (`test`):
`registration::tests::a_refresh_is_one_report_call_after_the_pane_check` panicked with
`Herdr("cannot run /tmp/jack-herdr-reg-.../herdr: Text file busy (os error 26)")` — 24 passed,
1 failed, and `conformance`/`tui-parity` were then skipped, so that main push had no conformance
measurement. `git diff fe5e84aa 2b1a41f0 -- crates/jack-herdr/` is empty: the code is unchanged,
so this is a latent flake the merge's pipeline caught, not a regression from it.

**Mechanism.** `crates/jack-herdr/src/registration.rs:451-454 @ 2b1a41f0` created the fake binary
in place — `File::create` → `write_all` → `drop` → `chmod 0755` — and the test then exec'd that
path. `cargo test` runs the file's tests on parallel threads; a sibling `fork()` landing in the
open-writer window copies the write fd, and the kernel's `execve` ETXTBSY check (`i_writecount`)
sees that live writer in the child even after this process dropped its handle.

**Why the obvious fix is not enough.** A staging inode plus `rename` alone does not close the
window: the rename makes the staging inode the executable, so a write fd still open on staging is
a write fd on the executable. This was measured in job `73289`, and is the stated reason
`crates/jack-cli/tests/sage_wipe_empties.rs::write_executable` (`:150-193 @ 2b1a41f0`) writes and
chmods inside a **short-lived child** that `mv`s the staging inode onto the target and exits
before returning.

**What this cut does.** `fake_herdr` installs the script the same way: one `sh -c` child does
`printf '%s' "$2" > "$1"; chmod 0755 "$1"; mv -f "$1" "$3"` with the staging path, the script
body and the target as positional arguments (never interpolated), and the child exits before the
function returns. The installing process therefore never holds a write fd for the installed inode,
so there is nothing for a sibling fork to copy. The now-unused `Write` and `PermissionsExt`
imports are dropped with it.

**Why the fix is measured, not merely asserted.** A green suite would also be green on a kernel or
filesystem that never reports `ETXTBSY`, so the fix alone can pass vacuously. The new control
`a_write_handle_on_the_herdr_binary_fails_the_spawn_with_executable_file_busy` holds a write
handle on the installed fake herdr's own inode — the exact state an in-place install leaves — and
spawns it. It asserts `raw_os_error() == Some(26)` and `ErrorKind::ExecutableFileBusy` on the raw
spawn, then `Error::Herdr` carrying `Text file busy (os error 26)` from
`Registrar::pane_exists`, which proves a spawn failure is *named* rather than folded into
`Ok(false)` ("pane gone"). This is the planted shape of
`an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy` in
`crates/jack-cli/tests/sage_wipe_empties.rs` (`:699 @ 2b1a41f0`).

That reference control's post-`drop` tail ("the very next exec succeeds") is deliberately not
copied: it is deterministic only behind that file's `FORK_EXEC` mutex, which serializes every
fork against the open-writer window. This module has no such seam — the production forks are
inside `pane_exists` and `report_once` — so a tail here would race sibling test forks and could
flake the way jobs `76722`/`76724` measured. Only the planted direction, which is deterministic
while the handle is open, is ported; the two 200-attempt concurrent-spawn controls in the
reference are not ported for the same reason (they are probabilistic and would need that lock to
close their vacuity hazards).
