//! Shared fixture installer for the integration-test crates under `crates/jack-cli/tests/`.
//!
//! Each of those files is its own test crate, so this directory module is compiled once per
//! crate — there is no single test binary to link it into. `#301` left one copy of the installer
//! in each file it touched; this is the one copy they all include (`#311`).

// Each test crate uses one entry point, not both.
#![allow(dead_code)]

use std::io::Read;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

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
/// The anchor is the pid AND the `ps -o lstart=` start time of THIS process — the integration test
/// binary that calls [`write_executable`] — baked into the script text at install time. The start
/// time is what makes the pid an identity: `kill(pid, 0)` succeeds for ANY process holding that
/// number, so on a busy runner a recycled pid makes the reaper watch a stranger forever and never
/// fire. Measured at pipeline 12838 job 325313 (main, `4584bf62`): the census reported two
/// `jack261-` stand-ins SURVIVED that had started 2 s after the wipe binary was already gone and
/// were still alive 10 s later — with a bare-pid anchor nothing could tell that from a live test.
///
/// The anchor can also be dead before the stand-in exists (a detached node started by a `jack`
/// whose owning test has already exited), so ownership is re-checked before the first sleep rather
/// than after it, and an anchor that is already gone kills the stand-in at once.
///
/// It cannot be `os.getppid()`:
/// most stand-ins are spawned by `jack` (`crates/jack-cli/src/sage_node.rs`, `spawn_command`), not
/// by the test, so their immediate parent is jack. Watching that would kill the node when JACK
/// exits, which is precisely what #218's attacher lease and #260 forbid:
/// `sigkill_leaves_the_node_for_the_next_attacher` asserts the node survives one attacher's death.
/// A pid is also used rather than an inherited env var because every spawn here calls
/// `env_clear()`, so an exported variable would never reach the stand-in.
///
/// `getppid() <= 1` is NOT a disarm condition. It was one — "parented to launchd means no owning
/// test" — but the ppid is a one-time read, and a stand-in reparented before it arms was therefore
/// unreapable while the census still (rightly) counts it as this-job's. The pair check answers the
/// same question continuously and correctly: pid `1` is not the anchor, an anchor that is gone is
/// gone whoever the parent is.
///
/// The reaper is armed on macOS ONLY. That is also the platform without `PR_SET_PDEATHSIG`, so a
/// stdlib-only poll loop is the one mechanism available there. Linux is skipped outright even
/// though `PR_SET_PDEATHSIG` exists there: the `census` job in `.gitlab-ci.yml` runs these same
/// four binaries and measures what the Linux bars depend on, so a reaper firing there would
/// silently change the measurement.
///
/// Nothing here touches `sage/jack-node.json`: the reaper only kills this process. The sentinel
/// may already exist before a stand-in starts and may linger after a kill, exactly as before.
///
/// Only shebang-python stand-ins are touched; anything else is installed byte for byte.
pub fn with_test_reaper(body: &str) -> String {
    with_test_reaper_for(body, std::process::id(), &self_start_time())
}

/// [`with_test_reaper`] with the anchor named explicitly, so a test can point it at a process that
/// is provably not itself — an already-dead one, or a recycled number (#366).
pub fn with_test_reaper_for(body: &str, pid: u32, start: &str) -> String {
    if !body.starts_with("#!/usr/bin/env python3") {
        return body.to_string();
    }
    let split = body.find('\n').map_or(0, |i| i + 1);
    let (shebang, rest) = body.split_at(split);
    let reaper = TEST_REAPER
        .replace(TEST_PID_PLACEHOLDER, &pid.to_string())
        .replace(
            TEST_START_PLACEHOLDER,
            &start.replace('\\', "/").replace('"', "'"),
        );
    format!("{shebang}{reaper}{rest}")
}

/// This process's `ps -o lstart=` string, whitespace-normalised; empty where nothing can answer.
///
/// Only darwin arms the reaper, so only darwin pays for the `ps`. An empty answer degrades the
/// reaper to the old bare-pid check rather than disarming it — a `ps` that cannot speak must not
/// turn a leak into a green.
#[cfg(target_os = "macos")]
fn self_start_time() -> String {
    let out = Command::new("ps")
        .args(["-o", "lstart=", "-p"])
        .arg(std::process::id().to_string())
        .output();
    match out {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

#[cfg(not(target_os = "macos"))]
fn self_start_time() -> String {
    String::new()
}

/// Should scratch dirs be KEPT instead of removed? `JACK_KEEP_SCRATCH=1` (or `true`/`yes`/`on`)
/// says so, and the path is printed as it is kept so a caller can go and look (#900).
fn keep_scratch() -> bool {
    match std::env::var("JACK_KEEP_SCRATCH") {
        Ok(v) => matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        ),
        Err(_) => false,
    }
}

/// A scratch DIRECTORY a test owns, removed when the guard is dropped (#900).
///
/// Every harness helper used to `create_dir_all` its home and never remove it, so each session
/// leaked one `jack-*` entry into the temp dir on the PASS path as well as the panic one — a suite
/// run left hundreds behind and filled the runner's disk. The removal is a `Drop`, not a call at
/// the end of the test, so the panic path takes it too, and the guard must therefore OUTLIVE the
/// test body (bind it with `let home = ...`; a `&temp_home()` in call position drops immediately).
///
/// `JACK_KEEP_SCRATCH=1` keeps the dir and prints its path — the debugging arm.
///
/// A symlink INSIDE the dir is not followed by `remove_dir_all`, so a home that links the
/// operator's real model store (see `gate164`) can be removed without touching the store.
///
/// `Deref`/`AsRef` let a call site keep passing the value where a plain `&Path` or a generic
/// `AsRef<Path>` is wanted.
pub struct ScratchDir {
    path: PathBuf,
    /// Removed on drop unless this is set. `JACK_KEEP_SCRATCH` is read at DROP time, so the
    /// environment still decides; `ScratchDir::kept` is the in-process override the acceptance gate
    /// uses (the suite shares one process, so a test that sets the variable for itself is racy).
    keep: bool,
}

impl ScratchDir {
    /// Create `path` (removing any leftover of the same name first) and own it.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch dir");
        Self { path, keep: false }
    }

    /// As [`ScratchDir::new`], but never remove it — the `JACK_KEEP_SCRATCH` arm, decided here.
    pub fn kept(path: impl Into<PathBuf>) -> Self {
        // Not `..Self::new(path)`: that is a move out of a `Drop` type, which the compiler refuses.
        let mut dir = Self::new(path);
        dir.keep = true;
        dir
    }

    /// The path itself, for the call sites that want it by value or by name.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl std::ops::Deref for ScratchDir {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.path
    }
}

impl std::fmt::Debug for ScratchDir {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.path.fmt(f)
    }
}

impl PartialEq for ScratchDir {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path
    }
}

impl AsRef<Path> for ScratchDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        if self.keep || keep_scratch() {
            eprintln!("jack: kept scratch dir {}", self.path.display());
            return;
        }
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A spawned `jack` whose process GROUP is killed when the guard is dropped (#900).
///
/// The runner redirects output to files rather than pipes: `output()` waits for the pipe to reach
/// EOF, and a surviving grandchild keeps an inherited pipe open long after `jack` itself has gone —
/// which is what let a child hang a suite run for an hour.
///
/// Killing the child's group is NOT enough on its own: the tool shells are started with `setsid`
/// (`crates/jack-tools/src/bash.rs`), so each becomes the leader of a group of its OWN and escapes
/// the child's group entirely. Measured: a timed-out `Bash` run left its shell (reparented to
/// init) and the `sleep` below it alive after the child was gone. So teardown is two steps —
/// collect the descendants from procfs first (they reparent away once the child dies), then kill
/// EVERY leader among them plus the child's group. The spawn asks for `process_group(0)` so the
/// child IS a leader; the `getpgid`-is-own-pid check is made per pid, exactly as
/// `StubChild::stop` does, because a pid that is not a leader would otherwise make `killpg` signal
/// a group it does not own (at worst the TEST binary's).
pub struct GroupChild {
    child: Child,
    /// The child leads a group of its own, so `killpg(child.id())` is safe. Decided at spawn,
    /// while the child is provably alive: at teardown a reaped leader answers `getpgid` with
    /// `ESRCH` while its group (the thing worth killing) may still hold descendants.
    #[cfg(unix)]
    leader: bool,
    /// Set once `stop` has run, so a `Drop` after an explicit `stop` does not repeat the kill.
    stopped: bool,
}

impl GroupChild {
    /// Spawn `cmd` as the leader of its own process group.
    pub fn new(mut cmd: Command) -> Self {
        // Its own group, so `killpg` reaches what the child forked and never the test binary.
        #[cfg(unix)]
        cmd.process_group(0);
        let child = cmd.spawn().expect("run jack");
        #[cfg(unix)]
        let leader = {
            // SAFETY: plain query on the pid we just started.
            unsafe { libc::getpgid(child.id() as libc::pid_t) == child.id() as libc::pid_t }
        };
        Self {
            child,
            #[cfg(unix)]
            leader,
            stopped: false,
        }
    }

    /// The child's pid.
    pub fn id(&self) -> u32 {
        self.child.id()
    }

    /// Poll the child without blocking; `Some(status)` once it has exited.
    pub fn try_wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().expect("poll jack")
    }

    /// Kill the child's group and every group below it, then the child, and reap it. Idempotent.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        #[cfg(target_os = "linux")]
        let below = descendants(self.child.id() as libc::pid_t);
        #[cfg(unix)]
        if self.leader {
            // SAFETY: the child was observed as a live group leader at spawn. A group whose
            // members are all gone answers `ESRCH`, ignored exactly like the `ECHILD` below.
            unsafe { libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL) };
        }
        #[cfg(target_os = "linux")]
        for pid in below {
            // SAFETY: read from procfs a moment ago; a pid gone since answers `ESRCH`, ignored.
            unsafe {
                if libc::getpgid(pid) == pid {
                    libc::killpg(pid, libc::SIGKILL);
                } else {
                    libc::kill(pid, libc::SIGKILL);
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for GroupChild {
    fn drop(&mut self) {
        // Reaching here unreaped means the run was abandoned (a panic in an assertion, typically).
        // Killing the group on that path is what stops an orphaned shell outliving the suite.
        self.stop();
    }
}

/// Every live descendant of `root`, walked from procfs.
///
/// Collected BEFORE `root` is killed, because its children reparent to init as soon as it goes and
/// are then unreachable from here. The `children` file is not used: the build host's kernel has no
/// `/proc/<pid>/task/<pid>/children`, so the parent link is read from each `stat` instead. The
/// comm field can contain spaces and parentheses, hence the `rfind(')')` rather than a split.
#[cfg(target_os = "linux")]
fn descendants(root: libc::pid_t) -> Vec<libc::pid_t> {
    let mut parents: Vec<(libc::pid_t, libc::pid_t)> = Vec::new();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|s| s.parse().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Some(after) = stat.rfind(')').map(|i| &stat[i + 1..]) else {
            continue;
        };
        // `after` begins at the state field: `state ppid ...`.
        let Some(ppid) = after.split_whitespace().nth(1).and_then(|s| s.parse().ok()) else {
            continue;
        };
        parents.push((pid, ppid));
    }
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(pid) = stack.pop() {
        for (child, ppid) in &parents {
            if *ppid == pid && *child != root && !found.contains(child) {
                found.push(*child);
                stack.push(*child);
            }
        }
    }
    found
}

/// Run `jack` with `args` with its output captured to files and no stdin, bounded by `deadline`.
///
/// Returns `(exit code, stdout, stderr)`; the exit code is `None` when the deadline passed and the
/// run was killed. The whole group is reaped on BOTH paths — an exited `jack` can still have left a
/// tool shell behind, and that is exactly the orphan that used to outlive the suite.
pub fn run_bounded(args: &[&str], deadline: Duration) -> (Option<i32>, String, String) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = ScratchDir::new(
        std::env::temp_dir().join(format!("jack-inv-out-{}-{seq}", std::process::id())),
    );
    let out_path = dir.path().join("stdout");
    let err_path = dir.path().join("stderr");
    let out_file = std::fs::File::create(&out_path).expect("create stdout capture");
    let err_file = std::fs::File::create(&err_path).expect("create stderr capture");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::from(out_file))
        .stderr(Stdio::from(err_file));
    let mut child = GroupChild::new(cmd);

    let deadline = Instant::now() + deadline;
    let code = loop {
        match child.try_wait() {
            Some(status) => break status.code(),
            None if Instant::now() > deadline => {
                child.stop();
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(50)),
        }
    };
    // Runs on the exit path too, not only the timeout one: a `jack` that exited may still have
    // left a shell behind, and this is what reaps it rather than the next session noticing.
    child.stop();

    let read = |path: &Path| {
        let mut s = String::new();
        let _ = std::fs::File::open(path).and_then(|mut f| f.read_to_string(&mut s));
        s
    };
    (code, read(&out_path), read(&err_path))
}

/// Replaced with the installing process's pid; kept as a token so the literal script stays readable.
const TEST_PID_PLACEHOLDER: &str = "@@JACK_TEST_PID@@";

/// Replaced with the installing process's start time — the other half of the anchor (#366).
const TEST_START_PLACEHOLDER: &str = "@@JACK_TEST_START@@";

/// The reaper body spliced in by [`with_test_reaper`]. Stdlib only: the runner has plain `python3`.
const TEST_REAPER: &str = r#"# --- #366: die with the test that owns this stand-in -------------------------
import os, platform, signal, subprocess, threading, time

def _jack_test_reaper():
    # Never arm on Linux. The `census` job runs these same binaries and measures what the Linux
    # bars depend on; a reaper firing there would silently stop measuring it. macOS has no
    # PR_SET_PDEATHSIG, so this poll loop is the only portable stand-in for it.
    if platform.system() != "Darwin":
        return
    anchor = @@JACK_TEST_PID@@
    if anchor <= 1:
        return
    # The start time makes the pid an IDENTITY: a bare `kill(pid, 0)` also succeeds for whatever
    # process got the number recycled to, which is how a stand-in came to outlive its test and
    # never be reaped (job 325313). Empty when `ps` could not be asked at spawn; then the check
    # degrades to the pid alone rather than disarming.
    anchor_start = "@@JACK_TEST_START@@"

    def _owns_anchor():
        """Is the anchor still the test binary, and still alive?"""
        try:
            os.kill(anchor, 0)
        except ProcessLookupError:
            return False
        except PermissionError:
            pass
        if not anchor_start:
            return True
        try:
            out = subprocess.run(["ps", "-o", "lstart=", "-p", str(anchor)],
                                 capture_output=True, timeout=5).stdout
        except Exception:
            return True  # a `ps` hiccup must not look like the test exiting
        seen = " ".join(out.decode("utf-8", "replace").split())
        return not seen or seen == anchor_start

    def _watch():
        while _owns_anchor():
            # Slower than the bare-pid loop was: every pass now forks a `ps`, and dozens of
            # stand-ins poll at once. A second of slack costs the census nothing (its first
            # sample is at `t+0`, and it reports the age of anything it finds either way).
            time.sleep(1.0)
        os.kill(os.getpid(), signal.SIGKILL)

    # Checked BEFORE the first sleep: a stand-in can be started by a jack whose owning test has
    # already exited, and waiting half a second first would leave it visible to the very census
    # sample this exists for.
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
/// runs but this type's does, because unwinding drops locals. On the fleet host that accumulated 29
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

/// **The leak.** A test home with no `JACK_SAGE_URL` takes the own-node path: `sage_node::ensure`
/// starts a real `sage-gui serve`. That start is wrapped in its own `systemd-run --scope` (`#603`),
/// so the unit is OUTSIDE the test process tree — the test exiting, a timeout kill, or
/// `remove_dir_all` of the home does not stop it. 1,650 such scopes accumulated on the build host
/// on 2026-12-09, and their GPU probes wedged the driver.
///
/// **Measured, not assumed (#96).** With the guard below in place, the node-starting suite leaves
/// ZERO new `jack-sage-node-*` scopes: 2 `sage-gui` / 0 scopes / 2 `llama-server` before and after
/// a full green run. A test that needs a real node keeps the real path — the guard stops its scope
/// on the way out, including on a panic.
///
/// Two older helpers, `stub_sage_url()` and `no_scope_env()`, once stood here as a belt for the
/// same job. Both had ZERO call sites, so they were deleted rather than left as a second, unwired
/// answer to a question the guard already settles.
///
/// The half that cannot be re-remembered is `ops/sage-node-leak-gate.sh`, wired into the PR gate
/// (#96): a guard can be deleted by a later refactor, and the gate reds on the count.
///
/// A guard that stops a SAGE node scope the test outlived, unit name and all (#903).
///
/// `Drop` rather than an explicit call at the end of the test body, because the leak is at its
/// worst on the paths that never reach the end: a panic, a `?`, or a `return` in the middle. A
/// guard that only ran on success would be absent exactly when a test is failing — and a red run
/// leaving a node behind then wedges the host for the NEXT run, which is how the count reached
/// 1,650 rather than staying near the number of failures.
///
/// Best-effort throughout: no user systemd manager, or a unit already collected, must not fail a
/// teardown that has nothing else to do.
pub struct NodeScopeGuard {
    home: PathBuf,
}

impl NodeScopeGuard {
    /// Guard the node under `home`. Taken BEFORE the node starts, so the guard is in place even if
    /// the start panics — and the unit is re-read at `Drop`, because a retried start takes a fresh
    /// name and a guard that cached the first would stop a unit that is already gone.
    ///
    /// Takes `&Path`, not `impl Into<PathBuf>`: one caller passes a `PathBuf` and another a
    /// `Scratch` whose `Deref` makes a `&Path`, and only the concrete parameter gets both. A
    /// generic parameter would need the wrapper to implement `AsRef<OsStr>` itself, which `Deref`
    /// alone does not give it.
    pub fn watch(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
        }
    }

    /// The unit the sentinel under the guarded home names right now, if any. `None` when the node
    /// ran unscoped (no unit to stop) or no sentinel was ever written.
    #[cfg(unix)]
    pub fn unit(&self) -> Option<String> {
        // TWO shapes, because the sentinel's location depends on how the home was chosen and the
        // caller's `home` here is the CONFIG DIR it exported, not the resolved data root. With
        // `JACK_CONFIG_DIR=<dir>` (what every caller sets) `config_home` IS the dir, so the
        // sentinel sits at `<dir>/jack-node.json`. With no `JACK_CONFIG_DIR` the dir falls back to
        // `$HOME/.jack` and `sage_home` appends `sage/`, so it sits at `<dir>/sage/jack-node.json`
        // instead. Reading only one shape silently guards nothing in the other case — and a guard
        // that finds no unit and returns `None` looks exactly like a clean run.
        let sentinel = |p: PathBuf| std::fs::read_to_string(p).ok();
        let raw = sentinel(self.home.join("jack-node.json"))
            .or_else(|| sentinel(self.home.join("sage").join("jack-node.json")))?;
        let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
        v.get("scope")?.as_str().map(str::to_string)
    }

    /// Units belonging to this home discovered WITHOUT the sentinel (#903).
    ///
    /// The sentinel is not enough on its own: it lives IN the home, and the leak is at its worst
    /// exactly where the home is deleted first. `a_tei_remote_reranker_is_probed_in_its_own_dialect`
    /// ends with `remove_dir_all(&dir)` BEFORE this `Drop` runs, so [`Self::unit`] finds nothing and
    /// the guard silently stops nothing — measured: 11 scopes survived a full workspace run, all of
    /// them from this shape.
    ///
    /// Found by path instead: a scope's systemd description is the argv it was started with, and
    /// that argv carries the absolute home. Matching the home string (not the unit hash) needs no
    /// second implementation of `install_id`, and cannot over-match another test's node because
    /// every scratch home is unique.
    #[cfg(unix)]
    fn units_for_home(&self) -> Vec<String> {
        let home = self.home.to_string_lossy().to_string();
        let Ok(out) = Command::new("systemctl")
            .args([
                "--user",
                "list-units",
                "jack-sage-node-*",
                "--all",
                "--no-legend",
                "--plain",
            ])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        else {
            return Vec::new();
        };
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter(|line| line.contains(&home))
            .filter_map(|line| line.split_whitespace().next())
            .filter(|unit| unit.starts_with("jack-sage-node-") && unit.ends_with(".scope"))
            .map(str::to_string)
            .collect()
    }
}

#[cfg(unix)]
impl Drop for NodeScopeGuard {
    fn drop(&mut self) {
        // The sentinel is the precise answer and is preferred while the home still exists; the
        // path scan is the fallback for a test that deleted its home first (see `units_for_home`).
        let mut units: Vec<String> = self.unit().into_iter().collect();
        units.extend(self.units_for_home());
        // The scan generally returns the sentinel's unit too, and `systemctl list-units` orders by
        // name rather than by discovery, so the duplicate is not necessarily adjacent: sort before
        // deduping rather than relying on it being so.
        units.sort();
        units.dedup();
        for unit in units {
            // `stop` takes the whole cgroup at once; `--collect` on the start then unloads it, so
            // the unit does not linger as a standing excuse for the next run's count.
            let _ = Command::new("systemctl")
                .args(["--user", "stop", &unit])
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }
}

// Guards this TEST THREAD owns, dropped when the thread ends — which for a `#[test]` is the end
// of the test, on the panic path too.
//
// A thread-local rather than a binding the test body carries: the leak is worst exactly where a
// body forgets, and a `let _guard = …` in each of a dozen tests is a convention each one has to
// re-remember — the same "a rule in prose is a hope" argument [`NodeScopeGuard`] avoids for
// success paths. Because a test binary runs tests on separate threads, one list per thread is
// also exactly the right scope: closing one test cannot stop another's node.
//
// `//` and not `///`: `thread_local!` is a macro, so rustdoc has no item to attach a doc comment
// to and warns `unused_doc_comments`.
#[cfg(unix)]
thread_local! {
    static THREAD_SCOPES: std::cell::RefCell<Vec<NodeScopeGuard>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Register a guard for `home` on THIS test thread and return the spawned child (#903).
///
/// Use in place of `StubChild::new(cmd.spawn()…)` wherever the test lets Jack start its own node.
/// The child is a [`StubChild`], so the existing kill/wait teardown is unchanged; the guard covers
/// the node, which the child handle cannot reach once it is in its own scope.
#[cfg(unix)]
pub fn spawn_guarded(
    home: &Path,
    spawned: std::io::Result<std::process::Child>,
) -> std::io::Result<StubChild> {
    let guard = NodeScopeGuard::watch(home);
    THREAD_SCOPES.with(|s| s.borrow_mut().push(guard));
    spawned.map(StubChild::new)
}

/// Register a guard for `home` on this test thread, then hand the child handle back unchanged.
///
/// `&Path` for the reason [`NodeScopeGuard::watch`] gives, plus one more: deref coercion covers a
/// `&PathBuf` AND the `Scratch` wrapper (`Deref<Target = Path>`), so every call site is a plain
/// `guard_thread(&dir)` whichever of the two `dir` happens to be.
#[cfg(unix)]
pub fn guard_thread(home: &Path) {
    let guard = NodeScopeGuard::watch(home);
    THREAD_SCOPES.with(|s| s.borrow_mut().push(guard));
}

/// #900: the guard removes its directory on the ordinary (drop) path, and `kept` survives it.
///
/// The `JACK_KEEP_SCRATCH` arm itself is not exercised here — it is a process-wide variable and the
/// harness runs its tests concurrently, so a test setting it for itself would race every other
/// `ScratchDir` in the binary. `kept` is the in-process equivalent and is what this asserts.
#[test]
fn a_scratch_dir_is_removed_on_drop_and_kept_only_when_asked_900() {
    let base = std::env::temp_dir().join(format!("jack-guard-900-{}", std::process::id()));

    let removed = {
        let dir = ScratchDir::new(base.join("removed"));
        assert!(dir.path().is_dir(), "the directory is created");
        dir.path().to_path_buf()
    };
    assert!(
        !removed.exists(),
        "a dropped guard must remove the directory"
    );

    let kept = ScratchDir::kept(base.join("kept"));
    let kept_path = kept.path().to_path_buf();
    drop(kept);
    assert!(kept_path.is_dir(), "`kept` must survive its own drop");
    let _ = std::fs::remove_dir_all(&base);
}

/// #900: `GroupChild::stop` kills a descendant that has ESCAPED into a session of its own.
///
/// That escape is the real shape, not a contrivance: the Bash tool starts every shell with `setsid`,
/// so the shell is not in the child's process group and a bare `killpg(child)` cannot reach it. It
/// reparents to init the moment the child dies, so it has to be collected from procfs first — which
/// is exactly the order `stop` uses. Pre-fix (killpg only) the `sleep` below survives.
#[test]
#[cfg(target_os = "linux")]
fn a_group_child_stop_reaps_a_descendant_that_escaped_into_its_own_session_900() {
    let dir = ScratchDir::new(
        std::env::temp_dir().join(format!("jack-groupchild-900-{}", std::process::id())),
    );
    let pidfile = dir.path().join("grandchild.pid");

    let mut cmd = Command::new("sh");
    cmd.arg("-c")
        // `setsid` puts the sleep in its own group, exactly as the tool path does. The shell then
        // waits on it, as `jack` waits on a tool.
        .arg(format!(
            "setsid sleep 300 & echo $! > '{}'; wait",
            pidfile.display()
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = GroupChild::new(cmd);

    let mut grandchild = 0;
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(&pidfile) {
            if let Ok(pid) = text.trim().parse::<libc::pid_t>() {
                grandchild = pid;
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        grandchild > 0,
        "the stand-in shell never reported its grandchild"
    );
    // SAFETY: existence probe only.
    assert!(
        unsafe { libc::kill(grandchild, 0) } == 0,
        "the grandchild should be alive before the stop"
    );

    child.stop();

    let mut gone = false;
    for _ in 0..200 {
        // SAFETY: existence probe only; a pid reaped by init answers ESRCH.
        if unsafe { libc::kill(grandchild, 0) } != 0 {
            gone = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        gone,
        "the escaped grandchild {grandchild} outlived the stop"
    );
}

/// Whether a raw request is the stop-axis judge's, so a scripted stub can answer it **without
/// giving it a turn index**.
///
/// The judge rides the session's own base URL, so from `#278` on it is an ordinary
/// `POST /v1/messages` — the same path as a lead turn, carrying the verdict forced through an
/// `answer_checks` tool. A stub that keyed the judge on `/v1/judge` alone therefore stopped
/// recognising it: the judge request was answered as a model turn *and* consumed an index, so
/// every later scripted answer was served one turn early, and a test that indexes its script
/// (`rows[2]`, `turn == 0`) then asserts against the wrong body — which reads as a product bug in
/// whatever that test measures. The body's forced tool name is the discriminator: a lead turn
/// never carries `answer_checks`. The `/v1/judge` arm is kept because an explicitly configured
/// judge URL still lands there.
///
/// **#364**: the bare `answer_checks` substring is no longer enough. The phase-4 `hunch`
/// self-knowledge row carries `"main_route_tool": "answer_checks"`, and `inject` inlines that row
/// into any prompt matching a subject word (`plan` among them), so a model turn for
/// `"record the plan for #610"` contains the literal and was answered as a judge `{}` — the
/// scripted `TodoWrite` never ran. The judge is the request that *forces* the tool through
/// `tool_choice`; a lead turn never does. Parse the body and require that, falling back to the
/// substring pair only when the body was cut short before it parsed.
///
/// `text` is the whole raw request; the check covers the request line and the body.
///
/// Generic over the argument because the stubs disagree: most hold the request as `&str`, but some
/// own a `String` (`String::from_utf8_lossy(..).to_string()`), and taking `&str` makes every one of
/// those a deref at the call site.
pub fn is_judge_request(text: impl AsRef<str>) -> bool {
    let text = text.as_ref();
    let request_line = text.lines().next().unwrap_or_default();
    if request_line.contains("/v1/judge") {
        return true;
    }
    let body = text.find("\r\n\r\n").map_or(text, |i| &text[i + 4..]);
    let json = body.find('{').map_or(body, |i| &body[i..]);
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(json) {
        return value
            .get("tool_choice")
            .and_then(|choice| choice.get("name"))
            .and_then(serde_json::Value::as_str)
            == Some("answer_checks");
    }
    body.contains("\"tool_choice\"") && body.contains("answer_checks")
}

/// The JSON reply the judge reads its verdict out of, or `None` when `text` is not a judge
/// request.
///
/// The verdict is a `content[].type == "tool_use"` block whose `input` holds one in-range
/// probability per check id. The ids are **echoed from the request's own forced tool schema**: an
/// id the caller cannot match is discarded, exactly as an empty body is, so the judge then waits
/// out its whole timeout and reports the reply unusable. A request that asks for zero checks
/// yields `{}`, i.e. `Answered(empty)`, which the loop already treats as done.
///
/// Returns the complete HTTP response, ready to write, so a stub's judge arm is one call.
pub fn judge_reply_for(text: &str) -> Option<String> {
    if !is_judge_request(text) {
        return None;
    }
    let ids: Vec<String> = text
        .find("\r\n\r\n")
        .map(|i| &text[i + 4..])
        .unwrap_or_default()
        .parse::<serde_json::Value>()
        .ok()
        .and_then(|v| {
            v.get("tools")
                .and_then(|t| t.get(0))
                .and_then(|t| t.get("input_schema"))
                .and_then(|s| s.get("required"))
                .and_then(|r| r.as_array())
                .cloned()
        })
        .map(|a| {
            a.iter()
                .filter_map(|id| id.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut input = serde_json::Map::new();
    for id in ids {
        input.insert(id, serde_json::json!(0.9));
    }
    let verdict = serde_json::json!({
        "type": "message",
        "content": [{
            "type": "tool_use",
            "id": "judge",
            "name": "answer_checks",
            "input": input,
        }],
    })
    .to_string();
    Some(format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        verdict.len(),
        verdict
    ))
}

/// The **fail-open** judge reply: `{}`, which reads as "no check answered".
///
/// This is what the scripted stubs returned before the judge moved onto the main route, and it is
/// the right default for a stub that is not measuring verdicts itself: the checks stay unjudged
/// and the test sees only the product behaviour it actually asserts on. Use
/// [`judge_reply_for`] where a real verdict is the point.
pub fn judge_empty_reply() -> String {
    let body = "{}";
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    )
}
