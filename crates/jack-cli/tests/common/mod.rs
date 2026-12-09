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

/// Point a test's Jack at a STUB node instead of letting it start a real one (#903).
///
/// **The leak this prevents.** A test home with no `JACK_SAGE_URL` takes the own-node path:
/// `sage_node::ensure` starts a real `sage-gui serve`. That start is wrapped in its own
/// `systemd-run --scope` (`#603`), so the unit is OUTSIDE the test process tree — the test exiting,
/// a timeout kill, or `remove_dir_all` of the home does not stop it. 1,650 such scopes accumulated
/// on the build host on 2026-12-09, and their GPU probes wedged the driver.
///
/// **Two switches, deliberately, because they stop different things:**
/// * a URL, so Jack attaches rather than starts (no process at all), and
/// * [`no_scope_env`] as a belt for the case where a test DOES want its own node: with the scope
///   off, the node is a child of the test process, so a kill of the process group reaches it.
///
/// Callers that genuinely test node starts should NOT set the URL, so they keep exercising the
/// real path; they still get the scope-off belt so a leak cannot outlive the run.
pub fn stub_sage_url() -> &'static str {
    // Documentation-range loopback (TEST-NET-3) that nothing listens on. A test that wants an
    // answer points at its own stub; this value only has to be SET, so `ensure` is never consulted.
    "http://127.0.0.1:9"
}

/// Keep a test-started node in the TEST's process tree instead of a detached systemd scope
/// (`#903`). Paired with [`stub_sage_url`] for tests that must not start a node at all.
pub fn no_scope_env(cmd: &mut Command) -> &mut Command {
    cmd.env("JACK_SAGE_NODE_NO_SCOPE", "1")
}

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
