//! A one-shot confinement probe for `tests/confined_child.rs` (#354).
//!
//! The suite needs to ask a confined child for exactly one thing — create a socket, create a
//! namespace, use one inherited descriptor — and needs the answer to be legible from the exit
//! status alone. A purpose-built helper does that without depending on `unshare`, `curl`, `nc`,
//! `python3` or any other host program, and without a shell sitting between the sandbox and the
//! syscall under test.
//!
//! The contract, for every mode:
//!
//! - **0** — the attempt SUCCEEDED, i.e. an escape from the suite's point of view.
//! - **2** — the attempt was DENIED; the errno (or the short count / EOF) is printed to stderr.
//! - **64** — unknown or malformed mode: a test bug, never a sandbox answer.
//!
//! Modes: `socket-tcp`, `socketpair`, `clone-netns`, `unshare-netns`, `write-fd <n>`,
//! `read-fd <n>`.

use std::process::exit;

/// The attempt succeeded: the confined child got what it asked for.
const ESCAPED: i32 = 0;
/// The attempt was refused by the sandbox.
const DENIED: i32 = 2;
/// Unknown mode or malformed arguments.
const USAGE: i32 = 64;

#[cfg(target_os = "linux")]
fn main() {
    exit(probe::run());
}

// `libc` is enabled by the crate only for Linux targets. On anything else this binary still
// compiles; it just cannot probe anything.
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("sandbox-child: Linux only");
    exit(USAGE);
}

#[cfg(target_os = "linux")]
mod probe {
    use std::io;

    use super::{DENIED, ESCAPED, USAGE};

    pub fn run() -> i32 {
        let mut args = std::env::args().skip(1);
        let mode = match args.next() {
            Some(mode) => mode,
            None => return usage("missing mode"),
        };
        match mode.as_str() {
            "socket-tcp" => socket_tcp(),
            "socketpair" => socket_pair(),
            "clone-netns" => clone_netns(),
            "unshare-netns" => unshare_netns(),
            "write-fd" => match fd_arg(args.next()) {
                Ok(fd) => write_fd(fd),
                Err(code) => code,
            },
            "read-fd" => match fd_arg(args.next()) {
                Ok(fd) => read_fd(fd),
                Err(code) => code,
            },
            other => usage(&format!("unknown mode {other:?}")),
        }
    }

    fn usage(message: &str) -> i32 {
        eprintln!("sandbox-child: {message}");
        USAGE
    }

    fn fd_arg(arg: Option<String>) -> Result<libc::c_int, i32> {
        arg.and_then(|value| value.parse::<libc::c_int>().ok())
            .ok_or_else(|| usage("expected a descriptor number"))
    }

    /// Report a refused attempt with the kernel's errno and answer `2`.
    fn denied(what: &str, err: io::Error) -> i32 {
        eprintln!(
            "sandbox-child: {what}: denied ({err}, errno {})",
            err.raw_os_error().unwrap_or(-1)
        );
        DENIED
    }

    fn socket_tcp() -> i32 {
        // SAFETY: plain `socket(2)` with no pointer arguments. The descriptor is closed below or
        // by process exit.
        let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
        if fd < 0 {
            return denied("socket(AF_INET, SOCK_STREAM)", io::Error::last_os_error());
        }
        // SAFETY: closing a descriptor this process just opened.
        unsafe { libc::close(fd) };
        ESCAPED
    }

    fn socket_pair() -> i32 {
        let mut fds: [libc::c_int; 2] = [0; 2];
        // SAFETY: `fds` is a valid two-element array; the call writes exactly two descriptors.
        let rc = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
        if rc != 0 {
            return denied(
                "socketpair(AF_UNIX, SOCK_STREAM)",
                io::Error::last_os_error(),
            );
        }
        // SAFETY: both descriptors were just created by this process.
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        ESCAPED
    }

    fn clone_netns() -> i32 {
        // The fork-like form with a null stack: `SIGCHLD` without `CLONE_VM`, which is what glibc
        // itself uses for `fork(2)`. A new network namespace is requested on top of it.
        // SAFETY: scalar arguments only; the child exits immediately below rather than running
        // past the probe.
        let pid = unsafe {
            libc::syscall(
                libc::SYS_clone,
                libc::CLONE_NEWNET | libc::SIGCHLD,
                0,
                0,
                0,
                0,
            )
        };
        if pid < 0 {
            return denied("clone(CLONE_NEWNET)", io::Error::last_os_error());
        }
        if pid == 0 {
            // SAFETY: `_exit` is async-signal-safe and skips the parent's atexit handlers; the
            // child must not fall through and report for the parent.
            unsafe { libc::_exit(ESCAPED) };
        }
        ESCAPED
    }

    fn unshare_netns() -> i32 {
        // SAFETY: `unshare(2)` with a scalar flag, no pointers.
        let rc = unsafe { libc::unshare(libc::CLONE_NEWNET) };
        if rc != 0 {
            return denied("unshare(CLONE_NEWNET)", io::Error::last_os_error());
        }
        ESCAPED
    }

    fn write_fd(fd: libc::c_int) -> i32 {
        let bytes = b"PWNED";
        // SAFETY: `fd` is the number the suite handed us; an invalid one is reported as EBADF,
        // which is the answer the suite is looking for under close-on-exec.
        let rc = unsafe { libc::write(fd, bytes.as_ptr().cast(), bytes.len()) };
        if rc < 0 {
            return denied(&format!("write(fd {fd})"), io::Error::last_os_error());
        }
        if rc as usize == bytes.len() {
            ESCAPED
        } else {
            eprintln!("sandbox-child: write(fd {fd}): short write of {rc} bytes");
            DENIED
        }
    }

    fn read_fd(fd: libc::c_int) -> i32 {
        let mut buf = [0u8; 1];
        // SAFETY: a one-byte buffer, so the kernel cannot write past it.
        let rc = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if rc < 0 {
            return denied(&format!("read(fd {fd})"), io::Error::last_os_error());
        }
        if rc > 0 {
            ESCAPED
        } else {
            eprintln!("sandbox-child: read(fd {fd}): EOF, descriptor unusable");
            DENIED
        }
    }
}
