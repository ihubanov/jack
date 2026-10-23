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
