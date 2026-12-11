//! #261 (§148 §5.3): the wipe command EMPTIES the brain — a board read returns nothing where it
//! previously returned something.
//!
//! The spec is explicit that the wipe must empty the store, "not merely hide it"
//! (`docs/spec/sage/sage-setup.md` §2.1). So this file drives the SHIPPED binary:
//!
//! 1. a board read carries the seeded task (the non-vacuity half — without it "nothing after"
//!    would be indistinguishable from a recorder that never worked);
//! 2. `jack sage wipe` WITHOUT `--yes` refuses and changes nothing on disk;
//! 3. `jack sage wipe --yes` stops the node, removes the brain's state, keeps `bin/` and
//!    `agent.key`, and removes the ownership sentinel;
//! 4. a board read AFTER the wipe is empty;
//! 5. control: re-seeding the same path makes the same binary show the task again, so the empty
//!    read in 4 is the wipe's effect, not a dead stand-in.
//!
//! ## What is deliberately not exercised
//!
//! The real bundled `sage-gui` is not run (the same limit #259/#260 declared): a stand-in node
//! answers the board read, and its seeded board lives INSIDE Jack's data root, so the wipe removes
//! the same bytes a real node's state would occupy. The live-node refusal path IS exercised
//! (`wipe_refuses_and_leaves_the_brain_intact_when_the_node_keeps_answering`): the sentinel names
//! a process whose `starttime` does not match, so the stop correctly declines to signal it while
//! the recorded address still answers — the exact case where deleting state would be unsafe.
//!
//! Every SAGE-touching run uses its own scratch `HOME`/`JACK_CONFIG_DIR`, a stand-in node, and an
//! OS-assigned port. The operator's live node is never read, written, or health-checked.

mod common;

use common::{with_test_reaper, write_executable_with_guard};
// Only the reaper arms below splice a foreign anchor, so only they name this — and they are
// macos-only. Naming it unconditionally is an unused import on every Linux job (clippy -D warnings).
#[cfg(target_os = "macos")]
use common::with_test_reaper_for;
use std::net::TcpListener;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A `sage-gui serve` stand-in: answers the board read with the tasks seeded for the caller's
/// `X-Agent-Id`, and appends one line per HTTP request to `JACK261_RECORD`.
///
/// The seed file is a PATH the test chooses, and in these tests it lives under Jack's data root —
/// which is what makes "the wipe removed the recall" a measurement instead of an assumption.
const STAND_IN_NODE: &str = r#"#!/usr/bin/env python3
import json, os, socket, threading

def read_json(path):
    try:
        with open(path) as f:
            return json.load(f)
    except Exception:
        return {}

addr = os.environ.get("REST_ADDR", "127.0.0.1:0")
host, _, port = addr.rpartition(":")
seed_path = os.environ.get("JACK261_SEED", "")
record_path = os.environ.get("JACK261_RECORD", "")

def handle(c):
    try:
        c.settimeout(10)
        req = b""
        while b"\r\n\r\n" not in req:
            chunk = c.recv(4096)
            if not chunk:
                break
            req += chunk
        head, _, body = req.partition(b"\r\n\r\n")
        lines = head.split(b"\r\n")
        request_line = lines[0].decode("latin-1").split(" ") if lines else []
        # A bare TCP liveness probe carries no request line; it is not an HTTP request.
        if len(request_line) < 2 or not request_line[0]:
            return
        method, path = request_line[0], request_line[1]
        headers = {}
        for line in lines[1:]:
            if b":" in line:
                k, _, v = line.partition(b":")
                headers[k.strip().lower().decode("latin-1")] = v.strip().decode("latin-1")
        agent = headers.get("x-agent-id", "")
        if record_path:
            with open(record_path, "a") as f:
                f.write("%s %s %s\n" % (method, path, agent or "<none>"))
        if method == "GET":
            tasks = read_json(seed_path).get(agent, [])
            resp = json.dumps({"returned": len(tasks), "total": len(tasks),
                               "scan_capped": False, "tasks": tasks}).encode()
        else:
            resp = json.dumps({"ok": True, "memory_id": "stub-created"}).encode()
        head = ("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: "
                + str(len(resp)) + "\r\nConnection: close\r\n\r\n")
        c.sendall(head.encode() + resp)
    except Exception:
        pass
    finally:
        try:
            c.close()
        except Exception:
            pass

s = socket.socket()
s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
s.bind((host, int(port)))
s.listen(16)
while True:
    conn, _ = s.accept()
    threading.Thread(target=handle, args=(conn,), daemon=True).start()
"#;

/// Bounded window for one `jack` run. A hang must fail the test, not the job.
const RUN_DEADLINE: Duration = Duration::from_secs(60);

/// Serializes every `fork`→`execve` window in this file, so the negative control's write handle
/// cannot be copied into a sibling test's child.
///
/// The kernel drops a file's `i_writecount` (and with it `ETXTBSY`) when the LAST reference to the
/// open `struct file` is released — `__fput` on `f_count == 0` in `fs/file_table.c` — not when a
/// `File` value drops. `cargo test` runs this file's tests on parallel threads, and `fork()`
/// copies every fd. A sibling fork landing inside the negative control's open-writer window puts
/// the write fd in a child that still holds it while preempted between `fork` and `execve`, so the
/// inode stays open-for-write and the *next* exec still reports `ETXTBSY` even though this process
/// closed the handle. Jobs 76722 and 76724 measured exactly that: the planted failure passed, and
/// the tail after `drop(writer)` reported `ExecutableFileBusy` again. Every fork below takes this
/// lock, and the negative control holds it across its whole open→exec-fails→close→exec-succeeds
/// window; the tail therefore stays strictly causal — "the very next exec spawns" — with no poll
/// and no deadline.
static FORK_EXEC: Mutex<()> = Mutex::new(());

/// Hold the fork/exec lock for the lifetime of the guard.
///
/// A panic elsewhere in the file poisons the mutex, but tests in this binary fail together anyway;
/// recovering the guard keeps one red from cascading into unrelated poison panics.
fn fork_exec() -> MutexGuard<'static, ()> {
    FORK_EXEC
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The task addressed to the shared identity, rendered by the board read.
const TASK: &str = "task addressed to the shared identity";

/// The one signing key the whole test uses: pre-minted so the agent id is known BEFORE the first
/// run, and so the wipe's promise to keep it can be checked byte for byte.
const KEY: [u8; 32] = [7u8; 32];

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("jack261-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

/// Install `body` at `path` and make it executable.
///
/// The ETXTBSY-safe shape and the measurements behind it live in `tests/common`. Every install in
/// this binary holds `FORK_EXEC` across the installing child's spawn: a sibling fork landing
/// inside the negative control's open-writer window is exactly what made the tail's exec flake
/// (jobs 76722/76724), so the lock is passed into the shared installer rather than taken here.
fn write_executable(path: &Path, body: &str) -> PathBuf {
    // `with_test_reaper` for the same reason `tests/common::write_executable` applies it: this
    // binary installs its own stand-in through the guard directly, so the reaper is spliced here
    // rather than inherited from the shared one-argument entry point (#366).
    write_executable_with_guard(path, &with_test_reaper(body), fork_exec)
}

/// Write the stand-in node and make it executable.
fn write_stand_in(path: &Path) -> PathBuf {
    write_executable(path, STAND_IN_NODE)
}

/// The agent id the shipped binary will send: the Ed25519 id of the one key.
fn id_of(seed: &[u8]) -> String {
    let signer = jack_sage::SageSigner::from_seed(seed).expect("valid Ed25519 seed");
    signer.agent_id().to_string()
}

/// The board payload for `id`, written where the stand-in reads it.
fn seed_board(path: &Path, id: &str) {
    let board = format!(
        "{{\"{id}\":[{{\"memory_id\":\"stub-task-1\",\"content\":\"{TASK}\",\
         \"task_status\":\"planned\"}}]}}"
    );
    std::fs::write(path, board).expect("write seeded board");
}

/// A `jack` invocation with a clean environment: a developer's (or CI's) live node, key, or
/// `JACK_SAGE_URL` must never become the subject of this test.
fn jack_cmd(dir: &Path, seed: &Path, record: &Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("JACK_CONFIG_DIR", dir)
        .env("JACK261_SEED", seed)
        .env("JACK261_RECORD", record)
        .args(args);
    cmd
}

/// Run one `jack` invocation to completion, bounded by [`RUN_DEADLINE`].
fn run_jack(dir: &Path, seed: &Path, record: &Path, args: &[&str]) -> Output {
    // Only the fork is serialized; the child may run for `RUN_DEADLINE` after the guard drops.
    let mut child = {
        let _exec = fork_exec();
        jack_cmd(dir, seed, record, args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn jack")
    };
    let deadline = Instant::now() + RUN_DEADLINE;
    loop {
        if child.try_wait().expect("poll jack").is_some() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("jack did not finish within {RUN_DEADLINE:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().expect("collect jack output")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    std::fs::metadata(path)
        .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

/// Every `*.key` under the config home — the identity surface that must stay at exactly one.
fn key_files(dir: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("key") {
                out.push(path);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, &mut out);
    out.sort();
    out
}

/// A child process that is killed when the test ends, pass or fail.
struct Killed(Child);

impl Drop for Killed {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn wipe_empties_the_brain_and_a_board_read_returns_nothing() {
    let dir = scratch("wipe");
    let home = dir.join("sage");
    // `bin/sage-gui` is where `install.sh` puts the bundled node; Jack finds it there with no
    // `JACK_SAGE_BIN`, which is also what makes "bin/ survived the wipe" meaningful.
    let node = write_stand_in(&home.join("bin").join("sage-gui"));
    // The seeded board lives INSIDE the data root: the wipe removes it, so step 4 measures the
    // wipe rather than a stub that was never seeded.
    let seed = home.join("board.json");
    let record = dir.join("requests.txt");
    // #539: Jack signs with its companion identity on EVERY layout, so that is the key the board
    // read carries. Pre-minting it at the companion path — rather than at the legacy top-level
    // `agent.key`, which the node owns — is what makes the seeded agent id the one the shipped
    // binary actually sends. A legacy top-level key would be migrated to a fresh companion, and
    // the board would be looked up under an id this fixture never seeded.
    let key = home.join("agents").join("jack").join("agent.key");
    let companion_dir = key.parent().expect("companion dir").to_path_buf();
    std::fs::create_dir_all(companion_dir).expect("create companion dir");
    std::fs::write(&key, KEY).expect("write agent key");
    #[cfg(unix)]
    {
        let mut perms = std::fs::metadata(&key).expect("stat key").permissions();
        perms.set_mode(0o600);
        std::fs::set_permissions(&key, perms).expect("chmod key");
    }
    let id = id_of(&KEY);
    seed_board(&seed, &id);
    // Node state that is neither `bin/` nor the key: the wipe must remove it.
    std::fs::create_dir_all(home.join("data")).expect("create node state");
    std::fs::write(home.join("data").join("memory.bin"), b"brain").expect("write node state");

    // 1. Before the wipe the board carries the task. This is the non-vacuity half of the
    //    assertion: an empty read afterwards is only meaningful if a read BEFORE was non-empty.
    let before = run_jack(&dir, &seed, &record, &["--sage-board"]);
    assert!(
        before.status.success(),
        "pre-wipe board read failed: {}",
        stderr_of(&before)
    );
    assert!(
        stdout_of(&before).contains(TASK),
        "pre-wipe board did not carry the seeded task; stdout was:\n{}",
        stdout_of(&before)
    );

    // 2. Without `--yes` the command refuses and touches nothing.
    let refused = run_jack(&dir, &seed, &record, &["sage", "wipe"]);
    assert!(
        !refused.status.success(),
        "wipe without --yes must fail, stdout was:\n{}",
        stdout_of(&refused)
    );
    assert!(
        stderr_of(&refused).contains("--yes"),
        "the refusal must name the confirmation flag; stderr was:\n{}",
        stderr_of(&refused)
    );
    assert!(seed.exists(), "a refused wipe removed the seeded board");

    // 3. With `--yes` the brain's state goes, the binary and the one key stay.
    let wiped = run_jack(&dir, &seed, &record, &["sage", "wipe", "--yes"]);
    assert!(
        wiped.status.success(),
        "wipe failed: {}\n{}",
        stdout_of(&wiped),
        stderr_of(&wiped)
    );
    assert!(
        stdout_of(&wiped).contains("wiped the brain"),
        "wipe did not report what it did; stdout was:\n{}",
        stdout_of(&wiped)
    );
    assert!(!seed.exists(), "the seeded board survived the wipe");
    assert!(
        !home.join("data").exists(),
        "the node's state directory survived the wipe"
    );
    assert!(
        !home.join("jack-node.json").exists(),
        "the ownership sentinel survived the wipe"
    );
    assert!(node.exists(), "the wipe removed the bundled node binary");
    #[cfg(unix)]
    assert_eq!(
        mode_of(&node) & 0o111,
        0o111,
        "the bundled node binary lost its executable bit"
    );
    assert_eq!(
        std::fs::read(&key).expect("read key after wipe"),
        KEY,
        "the wipe changed the user's one signing key"
    );
    assert_eq!(
        key_files(&dir),
        vec![key.clone()],
        "the identity surface is not exactly the one key"
    );

    // 4. After the wipe a board read returns NOTHING where it previously returned something.
    let after = run_jack(&dir, &seed, &record, &["--sage-board"]);
    assert!(
        after.status.success(),
        "post-wipe board read failed: {}",
        stderr_of(&after)
    );
    assert!(
        !stdout_of(&after).contains(TASK),
        "the board still carried the wiped task; stdout was:\n{}",
        stdout_of(&after)
    );

    // 5. Control: the same binary DOES show a task created after the wipe, so step 4 measured the
    //    wipe and not a store that stopped answering. #436: the board is local, so the task is
    //    created through the shipped `sage_task` tool (its own write path), not the node seed.
    let input = format!("{{\"content\":\"{TASK}\",\"domain\":\"jack-436\"}}");
    let created = run_jack(
        &dir,
        &seed,
        &record,
        &["--invoke-tool", "sage_task", "--input", &input],
    );
    assert!(
        created.status.success(),
        "post-wipe task create failed: {}",
        stderr_of(&created)
    );
    let control = run_jack(&dir, &seed, &record, &["--sage-board"]);
    assert!(
        control.status.success(),
        "control board read failed: {}",
        stderr_of(&control)
    );
    assert!(
        stdout_of(&control).contains(TASK),
        "control read did not carry the re-seeded task; stdout was:\n{}",
        stdout_of(&control)
    );
}

#[test]
fn wipe_refuses_and_leaves_the_brain_intact_when_the_node_keeps_answering() {
    let dir = scratch("wipe-refuse");
    let home = dir.join("sage");
    std::fs::create_dir_all(&home).expect("create data root");
    let key = home.join("agent.key");
    std::fs::write(&key, KEY).expect("write agent key");
    let seed = home.join("board.json");
    let record = dir.join("requests.txt");
    seed_board(&seed, &id_of(&KEY));

    // A stand-in the test owns, on a port it picked, so the sentinel can name an address that
    // KEEPS answering after the stop step.
    let port = {
        let probe = TcpListener::bind("127.0.0.1:0").expect("probe a free port");
        probe.local_addr().expect("probe addr").port()
    };
    let addr = format!("127.0.0.1:{port}");
    let bin = write_stand_in(&dir.join("sage-gui"));
    let mut stand_in_cmd = Command::new(&bin);
    stand_in_cmd
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("REST_ADDR", &addr)
        .env("JACK261_SEED", &seed)
        .env("JACK261_RECORD", &record)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let stand_in = {
        let _exec = fork_exec();
        Killed(stand_in_cmd.spawn().expect("spawn stand-in node"))
    };
    wait_until_listening(&addr);

    // The sentinel names a LIVE process whose `starttime` does NOT match. `process_matches` is
    // false, so the stop correctly declines to signal it (#218 item 4: never SIGTERM a recycled
    // pid) — and the recorded address still answers. That is exactly when a wipe must refuse.
    let decoy = {
        let _exec = fork_exec();
        Killed(
            Command::new("sleep")
                .arg("30")
                .spawn()
                .expect("spawn decoy"),
        )
    };
    let sentinel = format!(
        "{{\"pid\":{},\"starttime\":1,\"addr\":\"{}\",\"attachers\":[]}}",
        decoy.0.id(),
        addr
    );
    std::fs::write(home.join("jack-node.json"), sentinel).expect("write sentinel");

    let out = run_jack(&dir, &seed, &record, &["sage", "wipe", "--yes"]);
    assert!(
        !out.status.success(),
        "wipe must refuse while the recorded address still answers; stdout was:\n{}",
        stdout_of(&out)
    );
    assert!(
        stderr_of(&out).contains("still answering"),
        "the refusal must name the live node; stderr was:\n{}",
        stderr_of(&out)
    );
    assert!(
        seed.exists(),
        "a refused wipe deleted the brain's state anyway"
    );
    drop(stand_in);
}

/// #366: the darwin reaper fires on the TEST's death, and only on it.
///
/// The census (`test-macos-census`) is the only place this is graded, and until this test existed it
/// graded the reaper only through stand-ins it happened to see survive — a suite that ran green with
/// a broken reaper said nothing, because the verdict is taken over whatever is left at the end of the
/// job. The three failure modes are pinned here instead, each as its own stand-in:
///
/// 1. the anchor (this test process) is ALIVE and matches — the stand-in must STAY. Without this
///    arm a reaper that killed everything unconditionally would pass the other two;
/// 2. the anchor is GONE — the stand-in must die within one interval;
/// 3. the anchor pid is alive but holds a different start time — the recycled-pid case that
///    produced the measured survivors at job 325313, and the reason the anchor is a pid+start pair
///    rather than a pid. `kill(pid, 0)` alone succeeds for the stranger;
/// 4. the anchor is gone and no start time is known — the `ps`-failed degrade must still reap.
///
/// macos only: the reaper returns early on every other platform by design, so elsewhere there is
/// nothing to assert (see `TEST_REAPER` in `tests/common`).
#[cfg(target_os = "macos")]
#[test]
fn the_reaper_fires_on_a_dead_or_recycled_anchor_and_not_on_a_live_one() {
    const PROBE: &str = "#!/usr/bin/env python3\nimport time\ntime.sleep(300)\n";
    /// Several poll intervals: the reaper sleeps a second, and one pass must not decide the result.
    const SETTLE: Duration = Duration::from_secs(3);
    /// Generous for a loaded runner; a reaper that never fires fails here rather than hanging.
    const BOUND: Duration = Duration::from_secs(15);

    let dir = scratch("reaper");

    // Written with `fs::write` + an explicit chmod rather than the file's own `write_executable`:
    // that helper always splices the reaper for THIS process, and arms 2/3/4 need a different
    // anchor. The execute bit is still required — the probe is `exec`'d.
    let install = |path: &Path, body: String| {
        std::fs::write(path, body).expect("write the probe");
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod the probe");
    };

    // An anchor process that is provably dead, and its start time read while it was still alive.
    let dead_pid = {
        let mut anchor = Command::new("sleep")
            .arg("300")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn the anchor process");
        let start = start_time_of(anchor.id());
        let pid = anchor.id();
        let _ = anchor.kill();
        let _ = anchor.wait();
        (pid, start)
    };

    // Arms 2, 3 and 4 start under a dead/recycled anchor: each must die.
    let doomed = [
        ("dead-anchor", dead_pid.0, dead_pid.1.as_str()),
        (
            "recycled-pid",
            std::process::id(),
            "Thu Jan  1 00:00:00 2026",
        ),
        ("no-start", dead_pid.0, ""),
    ];
    for (tag, pid, start) in doomed {
        let path = dir.join(format!("sage-gui-{tag}"));
        install(&path, with_test_reaper_for(PROBE, pid, start));
        let mut child = spawn_probe(&path);
        assert_gone(&mut child, BOUND, tag);
    }

    // Arm 1: a live anchor that MATCHES must leave the stand-in alone.
    let keeper = dir.join("sage-gui-live-anchor");
    install(&keeper, with_test_reaper(PROBE));
    let mut child = spawn_probe(&keeper);
    std::thread::sleep(SETTLE);
    let alive = child.try_wait().expect("poll the kept probe").is_none();
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        alive,
        "the reaper killed a stand-in whose anchor ({}) is alive and matches — arm 1",
        std::process::id()
    );
}

/// Run the probe under `sh` inside the fork/exec window.
///
/// Only the reaper arms spawn a bare probe — every other install here goes through
/// `write_executable` — so this is dead code on any Linux job, where those arms are cfg'd out.
#[cfg(target_os = "macos")]
fn spawn_probe(path: &Path) -> Child {
    let _exec = fork_exec();
    Command::new("sh")
        .arg("-c")
        .arg("exec \"$1\"")
        .arg("sh")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn the probe")
}

/// This process's `ps -o lstart=` string, whitespace-normalised — the same shape the reaper bakes in.
#[cfg(target_os = "macos")]
fn start_time_of(pid: u32) -> String {
    let out = Command::new("ps")
        .args(["-o", "lstart=", "-p"])
        .arg(pid.to_string())
        .output()
        .expect("ps the anchor");
    let text: String = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    assert!(!text.is_empty(), "ps named no start time for pid {pid}");
    text
}

/// Wait for `child` to die, bounded — a reaper that never fires fails here instead of hanging.
#[cfg(target_os = "macos")]
fn assert_gone(child: &mut Child, bound: Duration, tag: &str) {
    let deadline = Instant::now() + bound;
    loop {
        if child.try_wait().expect("poll the probe").is_some() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the reaper never fired for the `{tag}` arm within {bound:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The mechanism, deterministically: a reinstall must leave a NEW inode at the destination.
///
/// `rename` installs the staged inode, so the destination is never opened for writing. Writing in
/// place would keep one inode for the file's whole life. This is a property of the implementation
/// rather than of a lucky interleave, and it is the check that would catch the two latent helpers
/// (`sage_node_signal.rs`, `sage_setup.rs`) if either ever raced a spawn.
#[cfg(unix)]
#[test]
fn reinstalling_the_executable_changes_the_destination_inode() {
    let dir = scratch("ino-change");
    let path = dir.join("probe-bin");
    let body = "#!/bin/sh\nexit 0\n";
    write_executable(&path, body);
    let first = std::fs::metadata(&path)
        .expect("stat the first install")
        .ino();
    write_executable(&path, body);
    let second = std::fs::metadata(&path)
        .expect("stat the second install")
        .ino();
    assert_ne!(
        first, second,
        "a reinstall kept the destination inode — the executable is being opened for writing"
    );
}

/// Control for `write_executable`: a spawn concurrent with a reinstall must never fail.
///
/// The red this guards (job 68968) is a *window*, not a deadline — a passing suite is equally
/// consistent with "the window was never hit", so a green `cargo test` is not by itself a causal
/// proof that the race is gone. This test hits the window deliberately: an installer reinstalls
/// the executable continuously while the main thread execs the same path. On the write-in-place
/// helper the installer holds `path` open for writing, and `execve` refuses a file that any
/// process has open for writing (ETXTBSY); the rename helper only ever writes the staging inode,
/// so the inode at `path` never has a writer.
///
/// The installer runs in a **child process**, deliberately. `rename` guarantees the cross-process
/// property the fix is about: no process holds a write fd for the inode at `path`. Within one
/// process that guarantee does not exist — `fork()` copies every fd, so the spawner's own child
/// can inherit the installer thread's staging fd and then `execve` the inode `rename` just put at
/// `path`. A same-process installer thread measures that unfixable window instead of the fix (it
/// measured 8/200 ETXTBSY at d26cc58a).
///
/// Two ways this could green vacuously, both closed here: a *writer*-side failure is not silently
/// ignored (the installer's exit status is checked and a panic fails the test, instead of leaving
/// a static file that spawns cleanly forever), and the spawn is asserted on *any* error, not only
/// ETXTBSY — a spawn that lands mid-write on a truncated image fails as a torn read (`ENOEXEC`),
/// which is the same defect wearing another errno.
#[test]
fn reinstalling_the_executable_never_makes_a_concurrent_spawn_fail() {
    const ATTEMPTS: usize = 200;
    /// `ETXTBSY` from `execve` — the write fd reaching the exec.
    const ETXTBSY: i32 = 26;

    let dir = scratch("exec-race");
    let path = dir.join("probe-bin");
    let body = "#!/bin/sh\nexit 0\n";
    write_executable(&path, body);

    // The installer: a child shell reinstalling `path` the way the helper does until the stop file
    // appears. Paths and body travel as positional args, never interpolated into the script.
    let stop = dir.join("stop");
    let mut installer = {
        let _exec = fork_exec();
        Command::new("sh")
            .arg("-c")
            .arg(concat!(
                "while [ ! -e \"$3\" ]; do ",
                "printf '%s' \"$2\" > \"$1.tmp-stand-in\"; ",
                "chmod 0755 \"$1.tmp-stand-in\"; ",
                "mv -f \"$1.tmp-stand-in\" \"$1\"; ",
                "done"
            ))
            .arg("sh")
            .arg(&path)
            .arg(body)
            .arg(&stop)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start reinstall shell")
    };

    let mut busy = 0;
    let mut other: Option<std::io::Error> = None;
    for _ in 0..ATTEMPTS {
        // Fork under the lock: a child that inherits the negative control's write fd would keep
        // `i_writecount` raised after that test closed its `File`.
        let _exec = fork_exec();
        match Command::new(&path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(_) => {}
            Err(err) if err.raw_os_error() == Some(ETXTBSY) => busy += 1,
            Err(err) => {
                other = Some(err);
                break;
            }
        }
    }
    std::fs::write(&stop, b"").expect("stop the installer");
    let status = installer.wait().expect("reinstall shell");
    assert!(status.success(), "the installer shell failed: {status}");

    if let Some(err) = other {
        panic!("spawn failed for a reason other than ETXTBSY: {err}");
    }
    assert_eq!(
        busy, 0,
        "ETXTBSY on {busy}/{ATTEMPTS} execs: a concurrent write fd reached the executable"
    );
}

/// Control for the helper as the suite actually calls it: reinstall and spawn from the **same**
/// process, where the child-installer is what closes the window.
///
/// `reinstalling_the_executable_never_makes_a_concurrent_spawn_fail` installs from a separate
/// process, so it cannot see an fd inherited by the spawner's own child. This one calls the real
/// helper on a thread while the main thread execs the same path: with an in-process
/// `std::fs::write` of the staging file, a fork during that write copies the staging fd, the
/// rename lands it at `path`, and `execve(path)` fails ETXTBSY — the job 73289 red. With the
/// install in a short-lived child, this process never holds that fd, so the count must be 0.
///
/// Same two vacuity hazards are closed as in the sibling control: a writer-side failure panics
/// (the helper asserts its child's status), and any error other than ETXTBSY is a distinct panic.
#[test]
fn installing_the_executable_in_process_never_poisons_a_concurrent_spawn() {
    const ATTEMPTS: usize = 200;
    /// `ETXTBSY` from `execve` — the write fd reaching the exec.
    const ETXTBSY: i32 = 26;

    let dir = scratch("install-race");
    let path = dir.join("probe-bin");
    let body = "#!/bin/sh\nexit 0\n";
    write_executable(&path, body);

    let stop = AtomicBool::new(false);
    // `busy == 0` is only evidence if the installer actually ran: a starved installer thread
    // leaves the destination untouched and the assertion passes vacuously.
    let installs = AtomicUsize::new(0);
    // The installer loop is also deadline-bounded: a panic below must fail the test, not hang it
    // waiting for a thread whose stop flag is never set.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut busy = 0;
    let mut other: Option<std::io::Error> = None;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                write_executable(&path, body);
                installs.fetch_add(1, Ordering::Relaxed);
            }
        });
        for _ in 0..ATTEMPTS {
            let _exec = fork_exec();
            match Command::new(&path)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(_) => {}
                Err(err) if err.raw_os_error() == Some(ETXTBSY) => busy += 1,
                Err(err) => {
                    other = Some(err);
                    break;
                }
            }
        }
        stop.store(true, Ordering::Relaxed);
    });

    if let Some(err) = other {
        panic!("spawn failed for a reason other than ETXTBSY: {err}");
    }
    let installs = installs.load(Ordering::Relaxed);
    assert!(
        installs > 0,
        "the installer loop never completed an install within the window, so busy == 0 proves nothing"
    );
    assert_eq!(
        busy, 0,
        "ETXTBSY on {busy}/{ATTEMPTS} execs: an in-process write fd reached the executable"
    );
}

/// Negative control for the class, executed in place: exec'ing a file that has a write handle open
/// MUST fail, and the failure MUST name ETXTBSY.
///
/// A green count in the two controls above is also consistent with an environment that cannot hit
/// the window at all — job 73289 measured a cross-process control *passing at the instant the real
/// path failed*. So plant the failure instead of waiting for it: open the executable's own inode
/// for writing, keep that handle open across the spawn, and require the spawn to fail. The
/// assertion is on the message, not just a non-zero rc: a planted control that only checks "it did
/// not work" passes vacuously when it fails for the wrong reason (permissions, a missing file, a
/// truncation). Dropping the handle must restore the exec, which pins the handle — not the file's
/// contents or mode — as the cause.
///
/// The tail is the flaky part, and the cause is a kernel detail rather than a deadline: Linux drops
/// the inode's `i_writecount` when the last reference to the open `struct file` goes (`__fput` on
/// `f_count == 0`, `fs/file_table.c`), not when the `File` drops here. A sibling test thread's
/// `fork()` inside this window copies the write fd, and the child holds it between `fork` and
/// `execve`, so the NEXT exec still sees the inode open-for-write. Jobs 76722/76724 measured
/// exactly that (planted phase passed; the tail still said `ExecutableFileBusy`). Every fork in
/// this file takes [`FORK_EXEC`], and this test holds it from before the handle is opened until
/// after the tail spawn: no stray child can copy the fd, so `drop(writer)` really is immediately
/// followed by a clean exec — no polling, no deadline.
///
/// **Linux/Android only.** This whole rule is a Linux kernel semantic; darwin was measured NOT to
/// implement it, and its own arm (below) asserts what darwin actually does instead (#357).
#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn an_open_write_handle_makes_the_spawn_fail_with_executable_file_busy() {
    /// `ETXTBSY` from `execve` — the write fd reaching the exec.
    const ETXTBSY: i32 = 26;

    let dir = scratch("in-place-negative");
    let path = dir.join("probe-bin");
    write_executable(&path, "#!/bin/sh\nexit 0\n");

    // Held until the end of the test: see the `i_writecount`/`__fput` note above.
    let _exec = fork_exec();

    // In place: this handle is for the executable's own inode, not a staging path.
    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open the executable for writing");

    let err = Command::new(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect_err("exec while a write handle is open must fail with ETXTBSY");

    assert_eq!(
        err.raw_os_error(),
        Some(ETXTBSY),
        "the spawn failed for a reason other than ETXTBSY: {err:?}"
    );
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::ExecutableFileBusy,
        "code 26 must NAME ExecutableFileBusy, not just be non-zero: {err:?}"
    );
    // The exact shape the issue measured: `Os { code: 26, kind: ExecutableFileBusy, ... }`.
    let debug = format!("{err:?}");
    assert!(
        debug.contains("ExecutableFileBusy") && debug.contains("Text file busy"),
        "the error must name ExecutableFileBusy and \"Text file busy\": {debug}"
    );

    // Cause, not correlation: closing the writer restores the exec.
    drop(writer);
    let status = Command::new(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("with the write handle closed the executable must spawn");
    assert!(
        status.success(),
        "the executable ran but did not exit 0: {status}"
    );
}

/// The SAME probe on darwin, asserting what darwin ACTUALLY does (#357) rather than inheriting
/// Linux's rule: macOS has no open-for-write `ETXTBSY` — `ETXTBSY` there means the file is *being
/// executed*, not that it is open for writing — so the spawn SUCCEEDS with the write fd held.
///
/// This is measured, not assumed. On the macos-arm64 census at `572524da6f` (job 114659) the Linux
/// arm above panicked at its own `.expect_err(...)` call, and `expect_err` panics only when the
/// spawn returned `Ok` — i.e. darwin executed the file with the handle still open. That is the
/// observation this arm pins, and the reason the ETXTBSY hazard the rename helper defends against
/// is a Linux-only hazard: this control is vacuous on darwin, and the arm says so out loud instead
/// of deleting the Linux contract or forcing it green.
///
/// Two race controls in this file stay **non-witnessing on darwin**, stated here rather than left
/// implicit: `reinstalling_the_executable_never_makes_a_concurrent_spawn_fail` and
/// `installing_the_executable_in_process_never_poisons_a_concurrent_spawn` (lines `:508`/`:587`
/// at this revision) both assert `busy == 0` over 200 execs, and neither is `#[cfg]`-gated, so
/// both still run here. On darwin the cause each control is about — an open-for-write handle
/// reaching the inode — cannot raise `ETXTBSY` at all, so their zero is true by absence of the
/// cause, not by the fix holding under a live race. They still execute the reinstall path; they
/// just stop being witnesses of that race on this platform. A darwin arm that witnesses it some
/// other way is a separate item, not this one.
#[cfg(target_os = "macos")]
#[test]
fn an_open_write_handle_does_not_stop_the_spawn_on_darwin() {
    let dir = scratch("darwin-in-place");
    let path = dir.join("probe-bin");
    write_executable(&path, "#!/bin/sh\nexit 0\n");

    // Held until the end, exactly as in the Linux arm: every fork in this file is serialised.
    let _exec = fork_exec();

    let writer = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open the executable for writing");

    let status = Command::new(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("darwin must STILL spawn a file that is open for writing (measured: job 114659)");
    assert!(
        status.success(),
        "darwin spawned the open-for-writing executable but it did not exit 0: {status}"
    );

    // Same tail as the Linux arm: dropping the handle changes nothing here, which is the point —
    // the handle was never the gate on this platform.
    drop(writer);
    let status = Command::new(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("with the write handle closed the executable must spawn");
    assert!(
        status.success(),
        "the executable ran but did not exit 0: {status}"
    );
}

/// Poll `addr` until it accepts a connection, bounded — a stand-in that never binds must fail the
/// test rather than hang it.
fn wait_until_listening(addr: &str) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if std::net::TcpStream::connect(addr).is_ok() {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "the stand-in never listened on {addr}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}
