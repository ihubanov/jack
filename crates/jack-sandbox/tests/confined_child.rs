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
//! Run: `cargo test -p jack-sandbox --features linux-sandbox --test confined_child -- --nocapture`
#![cfg(all(target_os = "linux", feature = "linux-sandbox"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use jack_sandbox::{LinuxSandbox, Sandbox, SandboxSpec};

static SEQ: AtomicU32 = AtomicU32::new(0);

/// Serializes every spawn in this file; see "Spawns are serialized" above.
static SPAWN_LOCK: Mutex<()> = Mutex::new(());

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
fn run(root: &Path, helper: &Path, args: &[String], sandboxed: bool) -> Output {
    let mut cmd = Command::new(helper);
    cmd.current_dir(root).args(args);
    if sandboxed {
        LinuxSandbox
            .apply(&mut cmd, &spec(root))
            .expect("apply sandbox");
    }
    cmd.output().expect("spawn sandbox-child")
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
    let root = tmp_root("sock");
    let helper = helper_in(&root);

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
    }
}

#[test]
fn namespace_creation_is_denied_in_confined_child() {
    // The lock only serializes descriptor tables; a panicking sibling leaves nothing to protect.
    let _spawn = SPAWN_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let root = tmp_root("ns");
    let helper = helper_in(&root);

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
    }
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
    let root = tmp_root("fd");
    let helper = helper_in(&root);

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
}
