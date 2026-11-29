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
    write_executable_with_guard(path, &with_test_reaper(body), || ())
}

/// Python source that makes a stand-in exit when the TEST that owns it is gone (#366).
///
/// The anchor is the pid of THIS process — the integration test binary that calls
/// [`write_executable`] — baked into the script text at install time. It cannot be `os.getppid()`:
/// most stand-ins are spawned by `jack` (`crates/jack-cli/src/sage_node.rs`, `spawn_command`), not
/// by the test, so their immediate parent is jack. Watching that would kill the node when JACK
/// exits, which is precisely what #218's attacher lease and #260 forbid:
/// `sigkill_leaves_the_node_for_the_next_attacher` asserts the node survives one attacher's death.
/// A pid is also used rather than an inherited env var because every spawn here calls
/// `env_clear()`, so an exported variable would never reach the stand-in.
///
/// The reaper is armed on macOS ONLY. That is also the platform without `PR_SET_PDEATHSIG`, so a
/// stdlib-only poll loop is the one mechanism available there. Linux is skipped outright even
/// though `PR_SET_PDEATHSIG` exists there: the `census` job in `.gitlab-ci.yml` runs these same
/// four binaries and measures what the Linux bars depend on, so a reaper firing there would
/// silently change the measurement. A stand-in started parented to pid 1 (the CI verifier
/// relaunched by launchd) has no owning test and must not kill itself.
///
/// Nothing here touches `sage/jack-node.json`: the reaper only kills this process. The sentinel
/// may already exist before a stand-in starts and may linger after a kill, exactly as before.
///
/// Only shebang-python stand-ins are touched; anything else is installed byte for byte.
pub fn with_test_reaper(body: &str) -> String {
    if !body.starts_with("#!/usr/bin/env python3") {
        return body.to_string();
    }
    let split = body.find('\n').map_or(0, |i| i + 1);
    let (shebang, rest) = body.split_at(split);
    let reaper = TEST_REAPER.replace(TEST_PID_PLACEHOLDER, &std::process::id().to_string());
    format!("{shebang}{reaper}{rest}")
}

/// Replaced with the installing process's pid; kept as a token so the literal script stays readable.
const TEST_PID_PLACEHOLDER: &str = "@@JACK_TEST_PID@@";

/// The reaper body spliced in by [`with_test_reaper`]. Stdlib only: the runner has plain `python3`.
const TEST_REAPER: &str = r#"# --- #366: die with the test that owns this stand-in -------------------------
import os, platform, signal, threading, time

def _jack_test_reaper():
    # Never arm on Linux. The `census` job runs these same binaries and measures what the Linux
    # bars depend on; a reaper firing there would silently stop measuring it. macOS has no
    # PR_SET_PDEATHSIG, so this poll loop is the only portable stand-in for it.
    if platform.system() != "Darwin":
        return
    # Parented to launchd (pid 1): the CI runner starts the verifier this way and there is no
    # owning test to follow, so killing ourselves here would be wrong.
    if os.getppid() <= 1:
        return
    anchor = @@JACK_TEST_PID@@
    if anchor <= 1:
        return
    def _watch():
        while True:
            time.sleep(0.5)
            try:
                os.kill(anchor, 0)
            except ProcessLookupError:
                os.kill(os.getpid(), signal.SIGKILL)
            except PermissionError:
                pass
    threading.Thread(target=_watch, daemon=True).start()

_jack_test_reaper()
del _jack_test_reaper
# ---------------------------------------------------------------------------
"#;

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

/// A spawned stand-in that KILLS AND REAPS ITSELF when it goes out of scope (#716).
///
/// The #436 fixtures used to return a bare `Child`, which left the stub alive on every path that
/// did not reach an explicit teardown — most importantly a PANIC, where no `Drop` in the test body
/// runs but this type's does, because unwinding drops locals. On the Jetson that accumulated 29
/// `remote-embedder`/`sage-gui serve`/`answering-ollama` stubs orphaned under init, each holding a
/// port for tens of hours.
///
/// `kill()` then `wait()` is deliberate and ordered. `kill` alone leaves a ZOMBIE until someone
/// reaps it, and the product's own liveness probe (`/proc/<pid>` on Linux, `kill(pid, 0)` where
/// there is no procfs) calls a zombie ALIVE — so a guard that only killed would still let a later
/// fixture observe a "running" node on a recycled pid. `wait` both reaps and closes that window.
///
/// Derefs to `Child` so a call site keeps using it as one (`child.id()`, `&mut child` for helpers
/// taking `&mut Child`). No `try_wait`-gated kill: `Child::kill` on an already-reaped child returns
/// `ECHILD` and is ignored, and the `wait` that follows returns the cached status, so double
/// teardown (a passing test that stopped it, then `Drop`) is a no-op rather than an error.
pub struct StubChild {
    child: std::process::Child,
}

impl StubChild {
    /// Take ownership of an already-spawned stand-in.
    pub fn new(child: std::process::Child) -> Self {
        Self { child }
    }

    /// Stop and reap now, so a passing test does not leave the work to `Drop`. Idempotent with it.
    pub fn stop(&mut self) {
        // `killpg` on the child's own pid reaches a forked grandchild too. The leader itself is
        // then killed by `Child::kill` below as well, so a killpg that raced its own exit still
        // leaves the handle reapable rather than a zombie the product would call alive.
        //
        // The `getpgid` check is what makes marking safe everywhere: if the spawn did not set
        // `process_group(0)` the pid is not a leader and its "group" is really the TEST binary's,
        // so a blind `killpg` would signal the test itself.
        let pid = self.child.id() as libc::pid_t;
        // SAFETY: plain query on a live pid we started; `-1` means it already went away.
        let pgid = unsafe { libc::getpgid(pid) };
        if pgid == pid {
            // SAFETY: the child is a live group leader; an emptied group answers `ESRCH`, ignored
            // exactly like the `ECHILD` from the kill below.
            unsafe { libc::killpg(pid, libc::SIGTERM) };
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// The pid, for the `signal(pid, ..)` helpers, which take a number rather than a handle.
    pub fn pid(&self) -> u64 {
        u64::from(self.child.id())
    }
}

impl std::ops::Deref for StubChild {
    type Target = std::process::Child;

    fn deref(&self) -> &std::process::Child {
        &self.child
    }
}

impl std::ops::DerefMut for StubChild {
    fn deref_mut(&mut self) -> &mut std::process::Child {
        &mut self.child
    }
}

impl Drop for StubChild {
    fn drop(&mut self) {
        self.stop();
    }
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
