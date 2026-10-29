//! Shared fixture installer for the integration-test crates under `crates/jack-cli/tests/`.
//!
//! Each of those files is its own test crate, so this directory module is compiled once per
//! crate — there is no single test binary to link it into. `#301` left one copy of the installer
//! in each file it touched; this is the one copy they all include (`#311`).

// Each test crate uses one entry point, not both.
#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::Command;

/// Install `body` at `path` and make it executable.
///
/// The bytes land in a sibling temp file that is chmod'd and then renamed over `path`. Writing
/// `path` in place leaves a window where it is open for writing; a concurrent `fork()` from
/// another test thread inherits that fd, and the child's `execve` of `path` then fails with
/// ETXTBSY ("Text file busy").
///
/// `rename` alone is **not** enough: the rename installs the *staging inode*, so a write fd for
/// staging held by THIS process is a write fd for the executable itself once the rename lands.
/// Rust opens files `O_CLOEXEC`, which closes the fd only at `execve` — after the kernel's
/// ETXTBSY check — so a fork that copies the fd still poisons the exec. Job 73289 measured
/// exactly that: `spawn stand-in node: Os { code: 26, kind: ExecutableFileBusy }` after the
/// rename-only fix. So the write runs in a **short-lived child** (`sh` below), which exits before
/// the install returns; the installing process then never holds a write fd for the inode at
/// `path`, and there is nothing for a concurrent fork to copy.
///
/// `fsync` is deliberately NOT part of the install: it buys crash durability, which a scratch
/// fixture does not need, and it is the fd *close* that closes the ETXTBSY window. Adding GNU
/// `sync FILE` would add a portability requirement for no property this test depends on.
///
/// Three controls back it in `sage_wipe_empties.rs`: `reinstalling_the_executable_changes_the_destination_inode`
/// (deterministic), `reinstalling_the_executable_never_makes_a_concurrent_spawn_fail`, and the
/// negative control `an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy`, which
/// proves the failure this helper prevents is reachable in the environment running the suite.
pub fn write_executable(path: &Path, body: &str) -> PathBuf {
    write_executable_with_guard(path, body, || ())
}

/// [`write_executable`], with a caller-supplied guard held from just before the installing
/// child is spawned until the install has completed.
///
/// `sage_wipe_empties.rs` serialises every fork/exec window in that binary on a mutex; passing
/// its `fork_exec` here keeps the install inside the same window it took before `#311`.
pub fn write_executable_with_guard<T>(
    path: &Path,
    body: &str,
    before: impl FnOnce() -> T,
) -> PathBuf {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create stand-in dir");
    }
    let staging = path.with_extension("tmp-install");
    // Held until the install finishes: the caller's lock covers the fork/exec below.
    let _guard = before();
    // Paths and body travel as positional args, never interpolated into the script.
    let status = Command::new("sh")
        .arg("-c")
        .arg("set -e; printf '%s' \"$2\" > \"$1\"; chmod 0755 \"$1\"; mv -f \"$1\" \"$3\"")
        .arg("sh")
        .arg(&staging)
        .arg(body)
        .arg(path)
        .status()
        .expect("install stand-in node");
    assert!(status.success(), "the stand-in installer failed: {status}");
    path.to_path_buf()
}

/// Is `pid` alive? The procfs probe where the host has procfs, `kill(pid, 0)` where it does not
/// (#357 S3, macOS).
///
/// This mirrors the product's own probe (`crates/jack-cli/src/sage_node.rs`, `is_alive`): the
/// harness has to measure the same liveness the binary uses, or a Darwin census grades the test
/// helper's portability instead of the product's — which is how four suites stayed red after the
/// product pair was already ported. Nothing is delivered: `kill(pid, 0)` succeeds when the pid
/// exists and this uid may signal it, `EPERM` means it exists under another uid, and anything
/// else is `ESRCH`.
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn pid_alive(pid: u64) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// [`pid_alive`] without procfs: ask the kernel to check the pid without signalling it.
#[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
pub fn pid_alive(pid: u64) -> bool {
    // `pid_t` is signed: a value above `i32::MAX` would arrive as a NEGATIVE pid, which `kill`
    // reads as a process GROUP (-1 = every process). Refuse rather than ask the wrong question.
    if pid > i32::MAX as u64 {
        return false;
    }
    // SAFETY: signal 0 performs only the existence/permission check; nothing is delivered.
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// There is no `kill` on Windows: reuse the product's own probe (`OpenProcess` +
/// `GetExitCodeProcess`, ported for #365) so the harness measures the same liveness the binary
/// does. `u32::try_from` refuses a pid that cannot be one, rather than truncating it.
#[cfg(windows)]
pub fn pid_alive(pid: u64) -> bool {
    match u32::try_from(pid) {
        Ok(pid) => jack_peer::registry::pid_is_running(pid),
        Err(_) => false,
    }
}
