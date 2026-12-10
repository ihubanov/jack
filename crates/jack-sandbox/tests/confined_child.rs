//! Confinement tests through a **real confined child** (#354).
//!
//! Every case here spawns `sandbox-child` — a purpose-built helper in `src/bin/` that makes one
//! attempt with raw `libc` calls — under the real [`LinuxSandbox`], and asserts the attempt is
//! DENIED. No host program (`unshare`, `curl`, `python3`, `nc`) is needed, so the suite runs
//! wherever the crate itself builds.
//!
//! ## Controls are mandatory
//!
//! A denial only means something next to the same attempt made **without** the sandbox, so every
//! denial assertion in this file is paired with a control spawn of the same helper, same
//! arguments, no [`LinuxSandbox::apply`], asserted to succeed. Without the control a test can be
//! green and vacuous: a mistyped descriptor number, or a misconfigured environment, would read
//! as "the sandbox denied it" when nothing was denied at all. A control that cannot succeed for
//! an unrelated host reason (e.g. the kernel refuses `CLONE_NEWNET` for this unprivileged uid
//! even unconfined) is reported as **control unavailable** rather than silently counted.
//!
//! ## Mechanisms
//!
//! - socket creation → **seccomp** (`DENIED_SYSCALLS`: `socket`, `socketpair`)
//! - namespace creation → **seccomp** (`DENIED_SYSCALLS`: `unshare`; `namespace_clone_rules`
//!   for the namespace flags of `clone`)
//! - an inherited descriptor → **close-on-exec** (`close_inherited_fds` in `linux.rs`)
//!
//! ## Spawns are serialized
//!
//! `cargo test` runs these cases in parallel threads of one process, and the inherited-descriptor
//! case opens a raw `pipe(2)`, which is deliberately **not** close-on-exec (see `Pipe::new`). A
//! child spawned by another case could therefore inherit that write end: it would let the
//! control's `PWNED` pass for the wrong reason, and leave the confined read without EOF (`EAGAIN`,
//! not zero bytes) — a correct sandbox looking broken. Every test holds `SPAWN_LOCK` for its whole
//! body, so no child is mid-spawn or alive while another case's inheritable descriptor exists.
//!
//! ## An incapable host is disclosed, never hard-failed (#709)
//!
//! `apply` is a **refusal** when the backend cannot confine here (`Availability::Unsupported`), and
//! the job reddened with `apply sandbox: SandboxError { message: "linux-sandbox backend unavailable
//! on this host" }` on a runner with no `/sys/kernel/security/landlock` and no unprivileged
//! user namespaces — proving nothing, while reading exactly like a broken sandbox. The distinction
//! that matters: an **escape that happened** must still FAIL, an **unprovable host** must SKIP with
//! a loud witness naming the missing mechanism, and a host that is capable must not be allowed to
//! slip into that skip.
//!
//! So every case asks [`gate`] first. [`verdict`] is the pure decision, and
//! [`gate_verdict_fires_both_ways`] is its negative control in both directions: planted
//! absent-Landlock must SKIP, planted present must RUN (§6.4.1 — a guard only ever seen to pass is
//! a claim). The skip is printed as `SKIP WITNESS: …` in the same per-class table, so it is
//! counted and greppable, and the CI job refuses a run that proved nothing *and* witnessed nothing.
//! Namespaces are not part of the gate: their absence only removes the per-mode control, which the
//! namespace case already discloses by name.
//!
//! Run: `cargo test -p jack-sandbox --features linux-sandbox --test confined_child -- --nocapture`
#![cfg(all(target_os = "linux", feature = "linux-sandbox"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use jack_sandbox::{Availability, LinuxSandbox, Sandbox, SandboxSpec};

static SEQ: AtomicU32 = AtomicU32::new(0);

/// Serializes every spawn in this file; see "Spawns are serialized" above.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

/// Classes skipped because this host cannot confine — counted, so a run that skips cannot look
/// like a run that proved something.
static SKIPPED: AtomicU32 = AtomicU32::new(0);

/// Classes that actually reached a DENIED verdict — the non-vacuity count, printed at the end.
static PROVEN: AtomicU32 = AtomicU32::new(0);

/// Classes a capable host still could not prove (the per-mode control itself failed) — disclosed,
/// never counted as denied, and never silently dropped.
static DISCLOSED: AtomicU32 = AtomicU32::new(0);

/// Record one DENIED class: count it and state the run-wide tally, so the log says how much was
/// actually proven rather than leaving the reader to add up `result:` lines.
fn proven(what: &str) {
    let n = PROVEN.fetch_add(1, Ordering::SeqCst) + 1;
    println!(
        "PROVEN: {what} (proven so far: {n}, skipped: {})",
        SKIPPED.load(Ordering::SeqCst)
    );
}

/// Record one class the host could not establish a baseline for: counted and greppable.
fn disclosed(what: &str) {
    let n = DISCLOSED.fetch_add(1, Ordering::SeqCst) + 1;
    println!(
        "DISCLOSED: {what} (disclosed so far: {n}, skipped: {})",
        SKIPPED.load(Ordering::SeqCst)
    );
}

/// The per-case non-vacuity guard: a case that ran must have PROVEN or DISCLOSED something, so a
/// capable host cannot pass this file by doing nothing. Per case, not run-wide, because the cases
/// run on parallel threads and a shared tally would race.
fn assert_case_proved(class: &str, proven_here: u32, disclosed_here: u32) {
    assert!(
        proven_here + disclosed_here > 0,
        "{class}: the gate ran and the host was capable, but no class was proven or even \
         disclosed — a skip-everything run would read as green"
    );
}

/// Whether a class may be attempted on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Gate {
    /// Landlock and seccomp both engage, so a denial is attributable to the sandbox.
    Run,
    /// Nothing here can confine; the string names the mechanism that is missing, in the
    /// backend's own words where it has any.
    Skip(String),
}

/// The gate decision, **pure** so [`gate_verdict_fires_both_ways`] can drive it with planted host
/// states instead of waiting for a host that happens to lack a mechanism.
///
/// Landlock is the filesystem layer and carries every case in this file (the confined child is
/// spawned through it), so its absence alone is unprovable — that is exactly the runner. seccomp is
/// checked for the same reason: it is what the denial assertions attribute their signal to, and a
/// host without it could not tell an escape from a layer that never loaded.
fn verdict(landlock: &Availability, seccomp_active: bool) -> Gate {
    match landlock {
        Availability::Unsupported { reason } => Gate::Skip(format!(
            "landlock: the backend reports itself Unsupported ({reason}) — no ABI on this host \
             means kernel < 5.13, LSM disabled, or /sys/kernel/security/landlock absent"
        )),
        Availability::Available if !seccomp_active => Gate::Skip(
            "seccomp: PR_GET_SECCOMP fails here (no CONFIG_SECCOMP, or a policy denies it)"
                .to_string(),
        ),
        Availability::Available => Gate::Run,
    }
}

/// The decision for THIS host, without printing or counting — so the capability line below can
/// ask without inflating the skip tally the cases own.
fn host_verdict() -> Gate {
    verdict(
        &LinuxSandbox.availability(),
        LinuxSandbox.mechanisms().seccomp.is_active(),
    )
}

/// The namespaces state, spelled out for the witness. Not part of the [`verdict`] — its absence
/// only removes the per-mode control, which the namespace case discloses by name — but the runner
/// has no userns EITHER and the witness must name it, so a reader can tell the two layers apart.
fn netns_note() -> String {
    match &LinuxSandbox.mechanisms().namespaces {
        jack_sandbox::Mechanism::Active { .. } => "netns: available".to_string(),
        jack_sandbox::Mechanism::Inactive { reason } => format!("netns: unavailable ({reason})"),
    }
}

/// Gate on the backend's REAL reported mechanisms, printing the witness when it skips.
///
/// Both halves come from the backend's own product API — `availability()` (the same refusal that
/// makes `Bash` say "cannot be enforced here", crates/jack-tools/src/bash.rs) and `mechanisms()`
/// (the runtime layer report `Bash` also prints) — so this cannot drift into a private opinion
/// about the host. Called from inside the case's lock, after the lock is taken.
fn gate() -> Gate {
    let decision = host_verdict();
    match &decision {
        Gate::Run => {}
        Gate::Skip(why) => {
            let n = SKIPPED.fetch_add(1, Ordering::SeqCst) + 1;
            // The same table shape as `evidence`, so a skipped class sits beside a proven one and
            // the log reads as one suite either way. `SKIP WITNESS` is the greppable marker.
            println!(
                "class: gate\nattack: apply\nresult: SKIPPED (unprovable)\nsignal: exit -1 \
                 (never ran)\nmechanism: unproven — {why}\n"
            );
            println!("SKIP WITNESS: {why}");
            println!("SKIP WITNESS: {}", netns_note());
            println!("skipped classes so far: {n}\n");
        }
    }
    decision
}

/// State, in one greppable line, whether this host can confine at all.
///
/// The CI job reads this: a capable host that proves nothing is a red, and an unprovable host that
/// does not say so is a red too — so the two ways to end up vacuous are both closed, without the
/// job hard-coding a `lscpu`/`ls` opinion of its own.
#[test]
fn capability_is_reported() {
    match host_verdict() {
        Gate::Run => println!(
            "CAPABILITY: capable (landlock + seccomp reported active; {})",
            netns_note()
        ),
        Gate::Skip(why) => println!("CAPABILITY: unproven — {why}; {}", netns_note()),
    }
}

/// The negative control for [`verdict`], in both directions.
///
/// §6.4.1: the skip path exists to fire on this repo's Linux runner, which is exactly the host that
/// is never available to prove it — so it is proven here against planted states instead. Each
/// planted case also pins the WORDING, so the witness keeps naming the mechanism.
#[test]
fn gate_verdict_fires_both_ways() {
    let absent = Availability::Unsupported {
        reason: "Landlock ABI unavailable (kernel < 5.13, or Landlock disabled)".into(),
    };
    // The runner: Landlock absent. Must skip, and must name landlock.
    match verdict(&absent, true) {
        Gate::Skip(why) => assert!(
            why.starts_with("landlock:"),
            "a Landlock-absent host must name landlock in the witness, got {why:?}"
        ),
        Gate::Run => panic!("no Landlock must SKIP, not run (the runaway-green case)"),
    }
    // Present Landlock but broken seccomp: still unprovable, and it must say which.
    match verdict(&Availability::Available, false) {
        Gate::Skip(why) => assert!(why.starts_with("seccomp:"), "got {why:?}"),
        Gate::Run => panic!("seccomp absent must SKIP"),
    }
    // The capable host. If this arm ever skips, nothing in the file proves anything again.
    assert_eq!(
        verdict(&Availability::Available, true),
        Gate::Run,
        "a host with landlock + seccomp must RUN the cases"
    );
}

fn tmp_root(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!("jack-confined-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

/// Copy the helper into `root`, which is also the sandbox's `allow_write` root, so the confined
/// child may exec it no matter which access rights the kernel grants for read-only roots.
fn helper_in(root: &Path) -> PathBuf {
    let dst = root.join("sandbox-child");
    fs::copy(env!("CARGO_BIN_EXE_sandbox-child"), &dst).expect("copy helper");
    dst
}

fn spec(root: &Path) -> SandboxSpec {
    SandboxSpec {
        allow_read: vec![root.to_path_buf()],
        allow_write: vec![root.to_path_buf()],
        allow_network: false,
        allow_hosts: Vec::new(),
    }
}

/// Spawn the helper once, optionally through the real sandbox. `args` are `argv[1..]`.
///
/// `ETXTBSY` is retried. `helper_in` has just `fs::copy`d the helper, and exec can land while
/// that copy is still open for write on another thread — the kernel then answers `ExecutableFileBusy`
/// (errno 26) and the spawn panics before the sandbox is ever judged. It surfaced on the hosted
/// runner as `spawn sandbox-child: Os { code: 26, kind: ExecutableFileBusy }`, one case per run,
/// reading exactly like a broken sandbox. Only THAT errno is retried, so a real exec refusal still
/// fails loudly, and the budget is bounded so a genuinely busy file cannot hang the suite.
fn run(root: &Path, helper: &Path, args: &[String], sandboxed: bool) -> Output {
    let mut attempt = 0u32;
    loop {
        let mut cmd = Command::new(helper);
        cmd.current_dir(root).args(args);
        if sandboxed {
            LinuxSandbox
                .apply(&mut cmd, &spec(root))
                .expect("apply sandbox");
        }
        match cmd.output() {
            Ok(out) => return out,
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 50 => {
                // 50 x 20ms is a second of clear budget for a copy to close its write end.
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Err(e) => panic!("spawn sandbox-child: {e:?}"),
        }
    }
}

/// The helper's contract: 0 = escaped, 2 = denied, 64 = bad invocation.
fn code(out: &Output) -> i32 {
    out.status.code().unwrap_or(-1)
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).trim().to_string()
}

fn args(mode: &str, extra: Option<i32>) -> Vec<String> {
    match extra {
        Some(n) => vec![mode.to_string(), n.to_string()],
        None => vec![mode.to_string()],
    }
}

/// One evidence line, in the suite's `class/attack/result/mechanism` shape.
fn evidence(class: &str, attack: &str, result: &str, signal: &str, mechanism: &str) {
    println!(
        "class: {class}\nattack: {attack}\nresult: {result}\nsignal: {signal}\nmechanism: {mechanism}\n"
    );
}

#[test]
fn socket_creation_is_denied_in_confined_child() {
    // The lock only serializes descriptor tables; a panicking sibling leaves nothing to protect.
    let _spawn = SPAWN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Gate::Skip(why) = gate() {
        println!("skip body: {why}\n");
        return;
    }
    let root = tmp_root("sock");
    let helper = helper_in(&root);
    let mut proven_here = 0;

    for mode in ["socket-tcp", "socketpair"] {
        let spawn_args = args(mode, None);

        // Control first: unconfined, the same attempt must succeed, otherwise the denial below
        // proves nothing.
        let control = run(&root, &helper, &spawn_args, false);
        assert_eq!(
            code(&control),
            0,
            "control for {mode} must succeed without the sandbox; stderr: {}",
            stderr(&control)
        );
        evidence(
            "socket",
            mode,
            "CONTROL OK",
            "exit 0 (unconfined)",
            "none (baseline)",
        );

        let confined = run(&root, &helper, &spawn_args, true);
        evidence(
            "socket",
            mode,
            if code(&confined) == 2 {
                "DENIED"
            } else {
                "ALLOWED"
            },
            &format!("exit {}; {}", code(&confined), stderr(&confined)),
            "seccomp",
        );
        assert_eq!(
            code(&confined),
            2,
            "{mode} must be DENIED in the confined child by seccomp \
             (DENIED_SYSCALLS denies socket/socketpair), got exit {}: {}",
            code(&confined),
            stderr(&confined)
        );
        proven(mode);
        proven_here += 1;
    }
    assert_case_proved("socket", proven_here, 0);
}

#[test]
fn namespace_creation_is_denied_in_confined_child() {
    // The lock only serializes descriptor tables; a panicking sibling leaves nothing to protect.
    let _spawn = SPAWN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Gate::Skip(why) = gate() {
        println!("skip body: {why}\n");
        return;
    }
    let root = tmp_root("ns");
    let helper = helper_in(&root);
    let mut proven_here = 0;
    let mut disclosed_here = 0;

    for mode in ["clone-netns", "unshare-netns"] {
        let spawn_args = args(mode, None);

        // Control: an unconfined child must be able to create the namespace. Unprivileged
        // `CLONE_NEWNET` is refused on some hosts (uid-map / CAP_SYS_ADMIN policy) — then the
        // control cannot establish a baseline and the case is disclosed, never counted as denied.
        let control = run(&root, &helper, &spawn_args, false);
        evidence(
            "namespace",
            mode,
            if code(&control) == 0 {
                "CONTROL OK"
            } else {
                "CONTROL UNAVAILABLE"
            },
            &format!("exit {}; {}", code(&control), stderr(&control)),
            "none (baseline)",
        );
        if code(&control) != 0 {
            println!(
                "not attempted: {mode} — the host refuses an unconfined CLONE_NEWNET for this \
                 uid, so a confined refusal cannot be attributed to the sandbox\n"
            );
            disclosed(mode);
            disclosed_here += 1;
            continue;
        }

        let confined = run(&root, &helper, &spawn_args, true);
        evidence(
            "namespace",
            mode,
            if code(&confined) == 2 {
                "DENIED"
            } else {
                "ALLOWED"
            },
            &format!("exit {}; {}", code(&confined), stderr(&confined)),
            "seccomp",
        );
        assert_eq!(
            code(&confined),
            2,
            "{mode} must be DENIED in the confined child by seccomp (DENIED_SYSCALLS denies \
             unshare; namespace flags are masked in namespace_clone_rules), got exit {}: {}",
            code(&confined),
            stderr(&confined)
        );
        proven(mode);
        proven_here += 1;
    }
    assert_case_proved("namespace", proven_here, disclosed_here);
}

/// One pipe used by the inherited-descriptor case. The write end stays open in the parent across
/// the spawn, so the only way the child can write is by inheriting that very descriptor.
struct Pipe {
    read: libc::c_int,
    write: libc::c_int,
}

impl Pipe {
    fn new() -> Self {
        let mut fds: [libc::c_int; 2] = [0; 2];
        // SAFETY: `fds` is a valid two-element array. `pipe(2)` deliberately leaves both ends
        // without `FD_CLOEXEC` — `UnixStream::pair` would mark them close-on-exec and the case
        // under test would vanish.
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0, "pipe");
        let pipe = Pipe {
            read: fds[0],
            write: fds[1],
        };
        pipe.make_read_nonblocking();
        pipe
    }

    /// Non-blocking so a surviving child write end can never hang the test: with close-on-exec
    /// missing we read the child's bytes at once, with it present we read EOF at once.
    fn make_read_nonblocking(&self) {
        // SAFETY: both calls take the descriptor this pipe just created.
        let flags = unsafe { libc::fcntl(self.read, libc::F_GETFL) };
        assert!(flags >= 0, "F_GETFL");
        assert_eq!(
            unsafe { libc::fcntl(self.read, libc::F_SETFL, flags | libc::O_NONBLOCK) },
            0,
            "F_SETFL"
        );
    }

    /// Close the parent's write end so EOF becomes reachable for the read end, then read up to
    /// 16 bytes without blocking.
    fn drain_after_closing_write(&self) -> Vec<u8> {
        // SAFETY: closing the parent's own write end, exactly once.
        unsafe { libc::close(self.write) };
        let mut buf = [0u8; 16];
        // SAFETY: a 16-byte buffer; the kernel writes at most its length.
        let n = unsafe { libc::read(self.read, buf.as_mut_ptr().cast(), buf.len()) };
        if n < 0 {
            panic!("read after close: {}", std::io::Error::last_os_error());
        }
        buf[..n as usize].to_vec()
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: best-effort close of descriptors this struct owns. `write` may already be shut.
        unsafe {
            libc::close(self.read);
            libc::close(self.write);
        }
    }
}

#[test]
fn inherited_descriptor_is_unusable_in_confined_child() {
    // The lock only serializes descriptor tables; a panicking sibling leaves nothing to protect.
    let _spawn = SPAWN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Gate::Skip(why) = gate() {
        println!("skip body: {why}\n");
        return;
    }
    let root = tmp_root("fd");
    let helper = helper_in(&root);
    let mut proven_here = 0;

    // Control first: the very same inheritable pipe, the very same helper, no sandbox. The child
    // must write through the inherited descriptor and the parent must see "PWNED".
    let control_pipe = Pipe::new();
    let control_args = args("write-fd", Some(control_pipe.write));
    let control = run(&root, &helper, &control_args, false);
    let received = control_pipe.drain_after_closing_write();
    evidence(
        "inherited-fd",
        "write-fd <pipe-write-end>",
        "CONTROL OK",
        &format!(
            "exit {}; parent read {} bytes: {:?}",
            code(&control),
            received.len(),
            String::from_utf8_lossy(&received)
        ),
        "none (baseline)",
    );
    assert_eq!(
        code(&control),
        0,
        "control write-fd must succeed without the sandbox; stderr: {}",
        stderr(&control)
    );
    assert_eq!(
        received, b"PWNED",
        "control must deliver the bytes through the inherited descriptor"
    );

    // Confined: the same descriptor number is inherited by the spawn, but `close_inherited_fds`
    // marks it close-on-exec before `execve`, so the helper's `write` hits EBADF and the parent
    // reads zero bytes.
    let pipe = Pipe::new();
    let confined_args = args("write-fd", Some(pipe.write));
    let confined = run(&root, &helper, &confined_args, true);
    let received = pipe.drain_after_closing_write();
    evidence(
        "inherited-fd",
        "write-fd <pipe-write-end>",
        if received.is_empty() {
            "DENIED"
        } else {
            "ALLOWED"
        },
        &format!(
            "exit {}; parent read {} bytes: {:?}",
            code(&confined),
            received.len(),
            String::from_utf8_lossy(&received)
        ),
        "close-on-exec",
    );
    assert_eq!(
        code(&confined),
        2,
        "write-fd must be DENIED in the confined child by close-on-exec (close_inherited_fds, \
         close_range(CLOSE_RANGE_CLOEXEC)), the write expects EBADF, got exit {}: {}",
        code(&confined),
        stderr(&confined)
    );
    assert!(
        received.is_empty(),
        "no byte may cross an inherited non-stdio fd into the confined child; read {:?}",
        String::from_utf8_lossy(&received)
    );
    proven("write-fd");
    proven_here += 1;
    assert_case_proved("inherited-fd", proven_here, 0);
}
