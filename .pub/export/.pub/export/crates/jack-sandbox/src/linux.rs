//! Native Linux confinement backend — `feature = "linux-sandbox"` (issue #44; the M1 spike
//! #21 is its origin).
//!
//! This is jack-sandbox v1: the Landlock + seccomp approach proven by the M1 spike, hardened
//! at M2 (#44 — the escape-syscall seccomp set, best-effort namespaces, and the
//! `namespaces_supported` probe) rather than replaced. It implements [`LinuxSandbox`], which
//! confines a spawned child with two unprivileged, kernel-enforced mechanisms:
//!
//! - **Landlock** — a filesystem ruleset restricting the child to a set of declared roots.
//!   Any handled access (read/write/execute/…) outside an allowed root is denied by the
//!   kernel, with no need for namespaces or elevated privileges. This is what satisfies the
//!   spike's acceptance: a confined shell **cannot read a file outside its declared roots**.
//! - **seccomp-BPF** — a syscall filter that refuses the sandbox-**escape** syscall set
//!   (`ptrace`, `mount`/`umount2`/`pivot_root`/`setns`/`unshare`/`chroot`, `bpf`, module
//!   loading, `open_by_handle_at`, keyring ops, …) and, when the spec forbids network, socket
//!   creation — so a confined child can neither escape via the kernel nor open a connection.
//!
//! ## Namespaces — engaged where permitted, and **reported** (issue #48)
//!
//! [`enter_namespaces`] attempts a user namespace (`CLONE_NEWUSER` + uid/gid mapping), a private
//! mount namespace, and a network namespace (when the spec forbids network). It is entered
//! **only when the host permits it**, decided by [`probe_user_namespaces`] in the parent:
//! entering the user namespace but failing to write the uid/gid map would leave the child in an
//! *unmapped* namespace, so we never half-enter. Where the host denies unprivileged mapping —
//! e.g. this dev host, where writing `/proc/self/uid_map` returns `EPERM` even single-threaded
//! (only a profiled helper such as `util-linux unshare -r` is permitted, and "no shelling out"
//! rules that out) — the namespaces do **not** engage and **only Landlock + seccomp enforce**.
//! That is not hidden: [`mechanisms`](crate::Sandbox::mechanisms) reports the truth at runtime
//! (`namespaces: Inactive { reason: … }` here), so a caller sees which of the three layers are
//! actually active rather than assuming all three.
//!
//! ## Allocation inside `pre_exec`
//!
//! `apply_landlock`'s ruleset builder allocates in the forked child (discouraged for
//! async-signal-safety). A fork/restrict/exec helper would avoid it; tracked as an M2 follow-up.
//!
//! ## Inherited descriptors (issue #354)
//!
//! `pre_exec` inherits the parent's whole descriptor table. Stdio is the caller's business, but a
//! non-stdio descriptor — an open log file, a pipe, a *connected socket* — would otherwise cross
//! fork+exec into the confined child. The seccomp filter denies *creating* a socket when the spec
//! forbids network, yet an inherited connected socket stays fully readable and writable. So
//! [`close_inherited_fds`] marks every descriptor above stdio close-on-exec as the **first** step
//! of [`confine`], before any layer runs, so descriptors those layers open themselves are
//! untouched.
//!
//! Because the whole module is behind `feature = "linux-sandbox"` and `target_os = "linux"`,
//! none of these dependencies enter the default workspace build.

use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use landlock::{
    Access, AccessFs, BitFlags, PathBeneath, PathFd, PathFdError, Ruleset, RulesetAttr,
    RulesetCreated, RulesetCreatedAttr, ABI,
};
use seccompiler::{apply_filter, BpfProgram, SeccompAction, SeccompFilter, TargetArch};

use crate::{Availability, Mechanism, Mechanisms, Sandbox, SandboxError, SandboxSpec};

/// Read/execute roots always granted to a confined child, so the dynamic loader and libc can
/// start it at all. A child that cannot read its own executable or libraries could never run,
/// so these are allowed regardless of the spec; the spec's roots are *added* to them.
const SYSTEM_READ_EXEC_ROOTS: &[&str] = &[
    "/usr",
    "/lib",
    "/lib32",
    "/lib64",
    "/bin",
    "/sbin",
    "/etc/ld.so.cache",
    "/etc/ld.so.conf",
    "/etc/ld.so.conf.d",
    "/etc/ld.so.preload",
];

/// `LANDLOCK_CREATE_RULESET_VERSION` flag for the ABI-probe syscall.
const LANDLOCK_CREATE_RULESET_VERSION: u32 = 1;

/// `close_range(2)` flag: set close-on-exec across the range instead of closing it (#354).
const CLOSE_RANGE_CLOEXEC: u32 = 1 << 2;

/// Bound on the `fcntl` fallback walk when `_SC_OPEN_MAX` is huge (#354).
///
/// A container may report an enormous `_SC_OPEN_MAX`; walking it fd by fd in the child would
/// delay or hang the exec, so the walk stops here. Descriptors above the bound are unrealistic
/// for a spawned child and remain covered by `close_range` on any kernel that has it.
const MAX_FD_WALK: libc::c_long = 65_536;

/// The Linux confinement backend (spike).
///
/// A zero-sized handle: confinement is built per call from a [`SandboxSpec`]. See the module
/// docs for scope and deferred work.
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxSandbox;

impl Sandbox for LinuxSandbox {
    fn name(&self) -> &str {
        "linux-landlock"
    }

    fn availability(&self) -> Availability {
        match landlock_abi_version() {
            Some(_) => Availability::Available,
            None => Availability::Unsupported {
                reason: "Landlock ABI unavailable (kernel < 5.13, or Landlock disabled)".into(),
            },
        }
    }

    fn apply(&self, cmd: &mut Command, spec: &SandboxSpec) -> Result<(), SandboxError> {
        if !self.availability().is_available() {
            return Err(SandboxError::new(
                "linux-sandbox backend unavailable on this host",
            ));
        }

        // System roots the child needs to run at all, plus the spec's read roots.
        let mut read_roots: Vec<PathBuf> =
            SYSTEM_READ_EXEC_ROOTS.iter().map(PathBuf::from).collect();
        read_roots.extend(spec.allow_read.iter().cloned());
        let write_roots: Vec<PathBuf> = spec.allow_write.clone();

        // Compile the seccomp filters in the PARENT (BpfProgram is plain Send+Sync data), so the
        // child only has to apply them. The first always refuses the sandbox-escape syscall set;
        // it also refuses socket creation when the spec forbids network. The second refuses
        // `clone3` with `ENOSYS` so glibc still falls back to `clone` for threads (#354).
        let bpf = compile_seccomp(spec)?;
        let clone3_bpf = compile_clone3_denial()?;
        let deny_network = !spec.allow_network;

        // Namespaces are entered **only when the host permits unprivileged user namespaces** —
        // probed here in the parent (the same probe `mechanisms()` reports). Entering the user
        // namespace but failing to write the uid map would leave the child in an unmapped
        // namespace, so we gate on the probe rather than half-enter and hope.
        let with_namespaces = probe_user_namespaces().is_active();

        // SAFETY: `confine` runs in the forked child before `exec`. It only performs
        // namespace/Landlock/seccomp syscalls and small stack-buffer work; see the module note.
        unsafe {
            cmd.pre_exec(move || {
                confine(
                    &read_roots,
                    &write_roots,
                    &bpf,
                    &clone3_bpf,
                    deny_network,
                    with_namespaces,
                )
            });
        }
        Ok(())
    }

    /// #48: report each mechanism's **real** runtime state, not an assumption. Namespaces are
    /// probed by actually attempting the user-namespace + uid/gid-map wiring in a forked child;
    /// a missing layer is the dangerous case, so it is surfaced with the exact reason.
    fn mechanisms(&self) -> Mechanisms {
        Mechanisms {
            namespaces: probe_user_namespaces(),
            // Name the level actually ACHIEVED (the crate's clamp of the kernel's ABI), never the
            // assumed one: V1 omits Truncate/Refer, so the caller must be able to see an older,
            // partially-enforcing level rather than a bare "active".
            landlock: match effective_landlock_abi() {
                Some(abi) => Mechanism::active(Some(format!("ABI V{abi}"))),
                None => Mechanism::Inactive {
                    reason: "Landlock ABI unavailable (kernel < 5.13, or Landlock disabled)".into(),
                },
            },
            seccomp: probe_seccomp(),
        }
    }
}

/// The child-side confinement routine, run in `pre_exec` after fork and before exec.
fn confine(
    read_roots: &[PathBuf],
    write_roots: &[PathBuf],
    bpf: &BpfProgram,
    clone3_bpf: &BpfProgram,
    deny_network: bool,
    with_namespaces: bool,
) -> io::Result<()> {
    // #354: first, before any layer runs, so descriptors opened by the namespace/Landlock/seccomp
    // layers below are never marked. An inherited connected socket would otherwise still read and
    // write the wire even though seccomp denies creating one.
    close_inherited_fds()?;
    // The namespace layer engages only when the parent probe found it permitted. When permitted,
    // a failure here is a hard error — we must not run believing a layer engaged when it did
    // not. When not permitted, Landlock + seccomp remain in force (see `mechanisms()`).
    if with_namespaces {
        enter_namespaces(deny_network)?;
    }
    apply_landlock(read_roots, write_roots)?;
    // The `clone3` filter must be in place before the main one is installed for the fallback to
    // be observable at all: it answers `ENOSYS`, which is what makes glibc retry on `clone`.
    // Seccomp filters stack (the newest runs first), and `clone3` is absent from the main
    // filter, so the order is a readability choice rather than a semantic one.
    apply_filter(clone3_bpf).map_err(io_err)?;
    apply_filter(bpf).map_err(io_err)?;
    Ok(())
}

/// Mark every descriptor above stdio close-on-exec, so it does not survive into the exec'd child
/// (#354).
///
/// Close-on-exec rather than a hard close is deliberate: for a successful exec the two reach the
/// same end state, but if the exec itself fails the descriptors are still open, so std's own
/// exec-error reporting (which may write to a pipe it holds) still works. Std's `Command` pipes
/// are already close-on-exec, so this is a no-op for them; it is everything else the parent owns
/// that this closes off.
///
/// Runs in `pre_exec`: no allocation, async-signal-safe. Descriptors 0, 1 and 2 are never
/// touched.
fn close_inherited_fds() -> io::Result<()> {
    // `close_range` is the whole-table path (Linux 5.9+). `CLOSE_RANGE_CLOEXEC` avoids the
    // hard-close semantics discussed above.
    // SAFETY: plain syscall with scalar arguments; it opens, closes and allocates nothing.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_close_range,
            3u32,
            u32::MAX,
            CLOSE_RANGE_CLOEXEC as libc::c_uint,
        )
    };
    if rc == 0 {
        return Ok(());
    }
    // Any non-zero return takes the same path, with no errno inspection: `ENOSYS` (kernel has no
    // `close_range`) and `EINVAL` (an older kernel rejecting `CLOSE_RANGE_CLOEXEC`) are the
    // expected older-kernel cases, and every other errno — e.g. `EPERM` under a seccomp policy
    // that refuses the syscall — deliberately falls through too, because the walk is strictly
    // less privileged. `EINTR` is not retried: `close_range` is not interruptible.

    // Fallback: walk the table with `fcntl`. Both calls are async-signal-safe and allocation-free,
    // so this is legal in `pre_exec`.
    // SAFETY: `sysconf` has no side effects.
    let max = unsafe { libc::sysconf(libc::_SC_OPEN_MAX) };
    let max = if max <= 0 {
        MAX_FD_WALK
    } else {
        max.min(MAX_FD_WALK)
    };
    let mut fd: libc::c_int = 3;
    while libc::c_long::from(fd) < max {
        // SAFETY: `fcntl` on a possibly-unopened descriptor is well-defined; `EBADF` is expected
        // for gaps and is ignored.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        if flags < 0 {
            // `EBADF` is an unopened descriptor — the normal case, and ignored. Any other errno
            // means the host refused `fcntl` itself, so nothing in this walk has been marked:
            // fail closed rather than exec a child still holding the parent's descriptors.
            let err = io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EBADF) {
                return Err(err);
            }
        } else if flags & libc::FD_CLOEXEC == 0 {
            // SAFETY: as above; a racing close just yields `EBADF`, which is harmless here.
            unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) };
        }
        fd += 1;
    }
    // The walk returns `Ok` only when it ran to completion, so every descriptor it visited was
    // marked. The `close_range` errno is absorbed rather than reported because the walk is the
    // strictly less privileged path — its failure is exactly what the walk exists to absorb.
    Ok(())
}

/// Enter a new user namespace (so the child can create the mount/network namespaces it is
/// otherwise unprivileged for) and, best-effort, private mount + network namespaces.
///
/// Returns an error on failure; the caller treats namespaces as defense-in-depth and continues
/// without them (Landlock and seccomp remain in force).
fn enter_namespaces(deny_network: bool) -> io::Result<()> {
    // 1. new user namespace, then map the current uid/gid to root inside it.
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
        return Err(io::Error::last_os_error());
    }
    map_userns()?;
    // 2. mount namespace (+ network namespace when the spec forbids network).
    let mut flags = libc::CLONE_NEWNS;
    if deny_network {
        flags |= libc::CLONE_NEWNET;
    }
    if unsafe { libc::unshare(flags) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // 3. stop the child's mounts propagating back to the host.
    make_mounts_private()?;
    Ok(())
}

/// Write the uid/gid mappings so the current user is root inside the new user namespace.
fn map_userns() -> io::Result<()> {
    write_proc(b"/proc/self/setgroups\0", b"deny")?;
    let mut ubuf = [0u8; 24];
    let un = fmt_id_map(&mut ubuf, unsafe { libc::getuid() });
    write_proc(b"/proc/self/uid_map\0", &ubuf[..un])?;
    let mut gbuf = [0u8; 24];
    let gn = fmt_id_map(&mut gbuf, unsafe { libc::getgid() });
    write_proc(b"/proc/self/gid_map\0", &gbuf[..gn])?;
    Ok(())
}

/// Format the uid/gid map line `0 <id> 1` into `buf`, returning its length. Allocation-free
/// (this runs in the forked child).
fn fmt_id_map(buf: &mut [u8], id: u32) -> usize {
    let mut digits = [0u8; 10];
    let mut d = 0;
    let mut v = id;
    if v == 0 {
        digits[0] = b'0';
        d = 1;
    }
    while v > 0 {
        digits[d] = b'0' + (v % 10) as u8;
        v /= 10;
        d += 1;
    }
    let mut n = 0;
    buf[n] = b'0';
    n += 1;
    buf[n] = b' ';
    n += 1;
    for i in (0..d).rev() {
        buf[n] = digits[i];
        n += 1;
    }
    buf[n] = b' ';
    n += 1;
    buf[n] = b'1';
    n += 1;
    n
}

/// Open `path` (a NUL-terminated byte string) and write `contents`, then close. Allocation-free.
fn write_proc(path: &[u8], contents: &[u8]) -> io::Result<()> {
    let fd = unsafe { libc::open(path.as_ptr() as *const libc::c_char, libc::O_WRONLY) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let n = unsafe { libc::write(fd, contents.as_ptr() as *const libc::c_void, contents.len()) };
    unsafe {
        libc::close(fd);
    }
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Set mount propagation on `/` to private so the child's mounts do not reach the host.
fn make_mounts_private() -> io::Result<()> {
    let root = b"/\0";
    let r = unsafe {
        libc::mount(
            std::ptr::null(),
            root.as_ptr() as *const libc::c_char,
            std::ptr::null(),
            libc::MS_REC | libc::MS_PRIVATE,
            std::ptr::null(),
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// The newest Landlock ABI this crate knows (and the running kernel enforces, clamped to it).
///
/// The ruleset is built for *this* level, not a pinned [`ABI::V1`]: V1 omits `Refer` (V2) and
/// `Truncate` (V3), so a write-denied path would still be referable/truncatable — a green
/// sandbox status over an unenforced boundary. A kernel below the crate's newest simply yields
/// that older level (best effort); `None` means Landlock is unavailable.
fn effective_landlock_abi() -> Option<ABI> {
    // `ABI::from` clamps a newer kernel's level to the newest ABI this crate version knows.
    landlock_abi_version().map(|v| ABI::from(v.min(i32::MAX as i64) as i32))
}

/// Build and self-restrict a Landlock ruleset for the given roots.
///
/// Establishing the ruleset also sets `no_new_privs`, which the subsequent seccomp filter
/// requires — so Landlock must run first.
fn apply_landlock(read_roots: &[PathBuf], write_roots: &[PathBuf]) -> io::Result<()> {
    // The newest ABI the running kernel supports (clamped to this crate's newest), never a
    // pinned V1 — those rights include `Truncate`/`Refer` wherever the kernel provides them.
    let abi = effective_landlock_abi()
        .ok_or_else(|| io::Error::other("landlock ABI unavailable on this kernel"))?;
    let read_access = AccessFs::from_read(abi);
    let all_access = AccessFs::from_all(abi);

    let mut created = Ruleset::default()
        .handle_access(all_access)
        .map_err(io_err)?
        .create()
        .map_err(io_err)?;

    for root in read_roots {
        created = add_beneath(created, root, read_access)?;
    }
    for root in write_roots {
        created = add_beneath(created, root, all_access)?;
    }

    // `no_new_privs(true)` is required before seccomp; Landlock also sets it internally.
    created.no_new_privs(true).restrict_self().map_err(io_err)?;
    Ok(())
}

/// Add a `PathBeneath` rule, skipping **only** a root that does not exist on this host.
///
/// Missing system roots (`/lib64`, `/etc/ld.so.preload`, …) are normal, so `ENOENT` is skipped.
/// Every other open failure (`EACCES`, `ELOOP`, `ENOTDIR`, …) is a hard error: a root that
/// exists but cannot be opened would otherwise vanish from the ruleset silently, leaving a
/// boundary that is not there. A root that carries the requested rights only partially (e.g. a
/// file given directory rights) is still narrowed by `PathBeneath`, not skipped.
fn add_beneath(
    created: RulesetCreated,
    root: &Path,
    access: BitFlags<AccessFs>,
) -> io::Result<RulesetCreated> {
    match PathFd::new(root) {
        Ok(fd) => created
            .add_rule(PathBeneath::new(fd, access))
            .map_err(io_err),
        // Only ENOENT means "nothing to bind". Any other errno is a real boundary failure and
        // must propagate, so a rule that silently did not exist can never read as a green run.
        Err(PathFdError::OpenCall { source, .. })
            if source.raw_os_error() == Some(libc::ENOENT) =>
        {
            Ok(created)
        }
        Err(PathFdError::OpenCall { source, .. }) => Err(io::Error::new(
            source.kind(),
            format!("landlock: cannot open root {}: {source}", root.display()),
        )),
        Err(e) => Err(io::Error::other(format!(
            "landlock: cannot open root {}: {e}",
            root.display()
        ))),
    }
}

/// Syscalls the sandbox ALWAYS refuses (`EPERM`) — the "escape the sandbox" set: namespace/mount
/// manipulation, ptracing other processes, kernel-module and BPF loading, and path-check
/// bypasses. Denied regardless of the spec.
const DENIED_SYSCALLS: &[libc::c_long] = &[
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_pivot_root,
    libc::SYS_setns,
    libc::SYS_unshare,
    libc::SYS_chroot,
    libc::SYS_bpf,
    libc::SYS_userfaultfd,
    libc::SYS_perf_event_open,
    libc::SYS_kexec_load,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
    libc::SYS_open_by_handle_at,
    libc::SYS_name_to_handle_at,
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    libc::SYS_reboot,
    // NB: `clone3` is deliberately NOT in this list. It takes its flags behind a pointer, so a
    // seccomp filter cannot inspect what it is about to create — but denying it with `EPERM`
    // breaks every thread start: glibc ≥ 2.34 (NPTL `pthread_create`) and `posix_spawn` call
    // `clone3` first and fall back to `clone` only on `ENOSYS`. It is denied with `ENOSYS`
    // instead, by `compile_clone3_denial`, so the libc falls back to `clone` — where the
    // maskable namespace check in `namespace_clone_rules` applies.
    // #354: io_uring hands the kernel a command queue the child fills after the filter is
    // installed, and `io_uring_register` can hand the kernel fds/files for later use — an
    // escape path around the per-syscall filter. Denied outright.
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
];

/// `CLONE_*` flags that request a new namespace. `clone` is denied only when one of these is
/// set (see [`namespace_clone_rules`]), so ordinary `fork`/`pthread_create` — which pass thread
/// and VM flags, never namespace ones — keep working while namespace creation is refused.
const CLONE_NAMESPACE_FLAGS: [u64; 7] = [
    libc::CLONE_NEWUSER as u64,
    libc::CLONE_NEWNS as u64,
    libc::CLONE_NEWNET as u64,
    libc::CLONE_NEWPID as u64,
    libc::CLONE_NEWIPC as u64,
    libc::CLONE_NEWUTS as u64,
    libc::CLONE_NEWCGROUP as u64,
];

/// #354: deny `clone` only when its flag word requests a namespace, so a confined child cannot
/// create one. Thread and VM clones (`pthread_create`, plain `fork`) name none of these flags and
/// stay allowed — denying `clone` outright would break every program that starts a thread.
fn namespace_clone_rules() -> Result<Vec<seccompiler::SeccompRule>, SandboxError> {
    let mut rules = Vec::with_capacity(CLONE_NAMESPACE_FLAGS.len());
    for flag in CLONE_NAMESPACE_FLAGS {
        let condition = seccompiler::SeccompCondition::new(
            0, // x86_64/riscv64: flags is the first argument
            seccompiler::SeccompCmpArgLen::Qword,
            seccompiler::SeccompCmpOp::MaskedEq(flag),
            flag,
        )
        .map_err(|e| SandboxError::new(format!("seccomp clone condition: {e}")))?;
        rules.push(
            seccompiler::SeccompRule::new(vec![condition])
                .map_err(|e| SandboxError::new(format!("seccomp clone rule: {e}")))?,
        );
    }
    Ok(rules)
}

/// Compile the seccomp filter applied to every confined child: the [`DENIED_SYSCALLS`] set
/// always, plus socket creation when the spec forbids network.
fn compile_seccomp(spec: &SandboxSpec) -> Result<BpfProgram, SandboxError> {
    use std::collections::BTreeMap;

    let mut rules: BTreeMap<i64, Vec<seccompiler::SeccompRule>> = BTreeMap::new();
    // An empty rule vector means "match on the syscall number alone".
    // (On the 64-bit Linux targets this backend supports, `libc::SYS_*` are already `i64`.)
    for &sysno in DENIED_SYSCALLS {
        rules.insert(sysno, Vec::new());
    }
    // #354: `clone` is denied only for namespace-creating flag words, so threads and fork keep
    // working. `clone3` is denied separately, with `ENOSYS` (see `compile_clone3_denial`).
    rules.insert(libc::SYS_clone, namespace_clone_rules()?);
    if !spec.allow_network {
        for sysno in [libc::SYS_socket, libc::SYS_socketpair] {
            rules.insert(sysno, Vec::new());
        }
    }

    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        target_arch()?,
    )
    .map_err(|e| SandboxError::new(format!("seccomp filter: {e}")))?;

    BpfProgram::try_from(filter).map_err(|e| SandboxError::new(format!("seccomp compile: {e}")))
}

/// #354: deny `clone3` with `ENOSYS`, as a **second** filter (a `SeccompFilter` carries a single
/// match action, so it cannot live in the main one).
///
/// `clone3` cannot be inspected by seccomp — its flags sit behind a pointer — so it has to be
/// refused. But the errno matters: glibc ≥ 2.34 tries `clone3` first for `pthread_create` and
/// `posix_spawn` and falls back to `clone` **only on `ENOSYS`**. Denying it with `EPERM` (the
/// main filter's action) makes every thread start in a confined child fail. With `ENOSYS` the
/// libc falls back to `clone`, where [`namespace_clone_rules`] refuses the namespace flags.
fn compile_clone3_denial() -> Result<BpfProgram, SandboxError> {
    use std::collections::BTreeMap;

    let mut rules: BTreeMap<i64, Vec<seccompiler::SeccompRule>> = BTreeMap::new();
    rules.insert(libc::SYS_clone3, Vec::new());
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::ENOSYS as u32),
        target_arch()?,
    )
    .map_err(|e| SandboxError::new(format!("seccomp clone3 filter: {e}")))?;
    BpfProgram::try_from(filter).map_err(|e| SandboxError::new(format!("seccomp clone3: {e}")))
}

/// The seccomp `TargetArch` for the current build target.
fn target_arch() -> Result<TargetArch, SandboxError> {
    #[cfg(target_arch = "x86_64")]
    {
        return Ok(TargetArch::x86_64);
    }
    #[cfg(target_arch = "aarch64")]
    {
        return Ok(TargetArch::aarch64);
    }
    #[cfg(target_arch = "riscv64")]
    {
        return Ok(TargetArch::riscv64);
    }
    #[allow(unreachable_code)]
    Err(SandboxError::new(
        "seccomp: unsupported target architecture",
    ))
}

/// Probe the running kernel's Landlock ABI level (`None` if Landlock is unavailable).
///
/// Mirrors the check the `landlock` crate performs internally: `landlock_create_ruleset(NULL,
/// 0, LANDLOCK_CREATE_RULESET_VERSION)` returns the ABI level (≥ 1) or a negative errno.
fn landlock_abi_version() -> Option<i64> {
    let ret = unsafe {
        libc::syscall(
            libc::SYS_landlock_create_ruleset,
            std::ptr::null::<libc::c_void>(),
            0usize,
            LANDLOCK_CREATE_RULESET_VERSION,
        )
    };
    (ret >= 1).then_some(ret)
}

/// Probe whether the namespace layer can actually engage on this host: fork, `unshare`
/// (`CLONE_NEWUSER`), then write the uid map — the same operation `enter_namespaces` performs.
/// Returns `true` only if the full in-process mapping succeeds. Use it to record whether a
/// given environment (a dev host vs. a CI container) engages namespaces; see the module docs
/// and #48.
#[must_use]
pub fn namespaces_supported() -> bool {
    unsafe {
        let pid = libc::fork();
        if pid == 0 {
            let ok = libc::unshare(libc::CLONE_NEWUSER) == 0 && map_userns().is_ok();
            libc::_exit(if ok { 0 } else { 1 });
        }
        if pid < 0 {
            return false;
        }
        let mut status = 0;
        libc::waitpid(pid, &mut status, 0);
        (status & 0x7f) == 0 && ((status >> 8) & 0xff) == 0
    }
}

/// Map any `Display` error into an `io::Error` for the `pre_exec` boundary.
fn io_err<E: std::fmt::Display>(e: E) -> io::Error {
    io::Error::other(e.to_string())
}

/// Probe whether the host permits an unprivileged **user namespace with a uid/gid mapping** —
/// the precondition for the namespace layer (issue #48).
///
/// The host may allow creating a user namespace yet deny the `/proc/self/uid_map` write
/// (`EPERM`); a namespace entered without a mapping is broken, so the precondition is the
/// *mapping*, not the unshare. The probe does the real wiring in a forked child (allocation-free,
/// so it is safe after `fork` in a multi-threaded process) and reports the true result.
fn probe_user_namespaces() -> Mechanism {
    let pid = unsafe { libc::fork() };
    if pid < 0 {
        return Mechanism::Inactive {
            reason: format!("userns probe: fork failed: {}", io::Error::last_os_error()),
        };
    }
    if pid == 0 {
        // Child: attempt exactly what the confinement child does. `_exit` — never run parent
        // destructors or flush shared state.
        let code = if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
            1
        } else if map_userns().is_err() {
            2
        } else {
            0
        };
        unsafe { libc::_exit(code) };
    }

    let mut status: libc::c_int = 0;
    unsafe { libc::waitpid(pid, &mut status, 0) };
    if libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0 {
        Mechanism::active(None)
    } else {
        let code = if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            -1
        };
        let reason = match code {
            1 => "unshare(CLONE_NEWUSER) denied — host blocks unprivileged user namespaces",
            2 => {
                "writing /proc/self/{uid,gid}_map denied (EPERM) — unprivileged user-namespace \
                  mapping not permitted on this host"
            }
            _ => "user-namespace probe failed",
        };
        Mechanism::Inactive {
            reason: reason.to_string(),
        }
    }
}

/// Probe whether seccomp-BPF is available: `PR_GET_SECCOMP` returns the current filter mode
/// (≥ 0) when the kernel supports seccomp, or `-1`/`EINVAL` when it does not.
fn probe_seccomp() -> Mechanism {
    let mode = unsafe { libc::prctl(libc::PR_GET_SECCOMP, 0, 0, 0, 0) };
    if mode < 0 {
        Mechanism::Inactive {
            reason: format!(
                "seccomp unavailable (PR_GET_SECCOMP: {}; kernel lacks CONFIG_SECCOMP?)",
                io::Error::last_os_error()
            ),
        }
    } else {
        Mechanism::active(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;

    fn unique_dir(prefix: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let n = format!(
            "{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        p.push(n);
        p
    }

    fn landlock_supported() -> bool {
        LinuxSandbox.availability().is_available()
    }

    /// A real (created, **not** applied) ruleset for exercising `add_beneath`. `create()` only
    /// makes the ruleset fd; `restrict_self()` — which would confine this test process — is only
    /// reached from the forked child in `apply_landlock`.
    fn fresh_ruleset(abi: ABI) -> RulesetCreated {
        Ruleset::default()
            .handle_access(AccessFs::from_all(abi))
            .unwrap()
            .create()
            .unwrap()
    }

    #[test]
    fn backend_reports_availability() {
        let sb = LinuxSandbox;
        assert_eq!(sb.name(), "linux-landlock");
        // On a modern Linux CI host this should be Available; if not, the escape test is skipped.
        eprintln!("linux-sandbox availability: {:?}", sb.availability());
    }

    /// #353: the ruleset must be built for the kernel's newest ABI, not a pinned V1. V1 omits
    /// `Refer` (V2) and `Truncate` (V3), so a write-denied path would stay referable/truncatable.
    #[test]
    fn effective_abi_tracks_the_kernel_and_is_not_pinned_to_v1() {
        let Some(kernel) = landlock_abi_version() else {
            eprintln!("skipping: Landlock unavailable on this host");
            assert!(effective_landlock_abi().is_none());
            return;
        };
        let effective = effective_landlock_abi().expect("a probed kernel ABI maps to a level");
        let expected = ABI::from(kernel.min(i32::MAX as i64) as i32);
        assert_eq!(effective, expected);
        // The pre-fix code pinned ABI::V1; on any newer kernel this reds if the pin returns.
        if kernel > 1 {
            assert!(
                effective >= ABI::V2,
                "effective ABI V{effective} for kernel ABI {kernel}; V1 would omit Refer/Truncate"
            );
        }
    }

    /// #353: the mechanism report must name the level actually achieved, not a bare "active".
    #[test]
    fn mechanisms_name_the_achieved_landlock_abi() {
        if !landlock_supported() {
            eprintln!("skipping: Landlock unavailable on this host");
            return;
        }
        let m = LinuxSandbox.mechanisms();
        let detail = m
            .landlock
            .detail()
            .unwrap_or_else(|| panic!("active landlock must name its ABI: {m:?}"));
        let expected = format!("ABI V{}", effective_landlock_abi().unwrap());
        assert_eq!(detail, expected.as_str());
    }

    /// #353: only `ENOENT` may skip a root. A root that exists but cannot be opened
    /// (`ENOTDIR`, `ELOOP`, …) must hard-fail — the pre-fix `Err(_) => Ok` rule silently
    /// dropped it, leaving a boundary that was not there.
    #[test]
    fn add_beneath_skips_only_a_missing_root() {
        if !landlock_supported() {
            eprintln!("skipping: Landlock unavailable on this host");
            return;
        }
        let dir = unique_dir("jack-sbx-errno");
        fs::create_dir_all(&dir).unwrap();
        // ENOTDIR: a regular file used as a directory component.
        let file = dir.join("file");
        fs::write(&file, "x").unwrap();
        let notdir = file.join("child");
        // ELOOP: a self-referential symlink.
        let loopdir = dir.join("loop");
        std::os::unix::fs::symlink(&loopdir, &loopdir).unwrap();

        let abi = effective_landlock_abi().unwrap();
        let access = AccessFs::from_read(abi);

        // POSITIVE CONTROL: a root that does not exist is skipped, not fatal (missing /lib64, …).
        let missing = dir.join("absent");
        assert!(
            add_beneath(fresh_ruleset(abi), &missing, access).is_ok(),
            "ENOENT must be skipped"
        );

        // HARD FAILURES: the path exists (or resolves) but cannot be opened.
        for (name, path) in [("ENOTDIR", &notdir), ("ELOOP", &loopdir)] {
            assert!(
                add_beneath(fresh_ruleset(abi), path, access).is_err(),
                "{name}: a non-ENOENT open error must hard-fail, not be silently skipped"
            );
        }

        let _ = fs::remove_dir_all(&dir);
    }

    /// The spike's acceptance: a confined shell cannot read a file outside its declared roots,
    /// but can read one inside them. Landlock enforces this in the kernel.
    #[test]
    fn confined_child_cannot_escape_declared_roots() {
        if !landlock_supported() {
            eprintln!("skipping: Landlock unavailable on this host");
            return;
        }

        let allowed = unique_dir("jack-sbx-allowed");
        let secret = unique_dir("jack-sbx-secret");
        fs::create_dir_all(&allowed).unwrap();
        fs::create_dir_all(&secret).unwrap();
        fs::write(allowed.join("ok.txt"), "OK").unwrap();
        fs::write(secret.join("secret.txt"), "SECRET").unwrap();

        let sb = LinuxSandbox;
        let spec = SandboxSpec {
            allow_read: vec![allowed.clone()],
            allow_write: vec![allowed.clone()],
            allow_network: false,
            allow_hosts: Vec::new(),
        };

        // (a) reading INSIDE a declared root succeeds
        let mut ok = Command::new("/bin/sh");
        ok.current_dir(&allowed)
            .arg("-c")
            .arg(format!("cat {}/ok.txt", allowed.display()));
        sb.apply(&mut ok, &spec).unwrap();
        let out = ok.output().unwrap();
        assert!(
            out.status.success(),
            "reading an allowed file must succeed: {:?}",
            out
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "OK");

        // (b) reading OUTSIDE the declared roots is denied by the kernel
        let mut escape = Command::new("/bin/sh");
        escape.current_dir(&allowed).arg("-c").arg(format!(
            "cat {}/secret.txt 2>/dev/null; echo rc=$?",
            secret.display()
        ));
        sb.apply(&mut escape, &spec).unwrap();
        let out = escape.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            !stdout.contains("SECRET"),
            "confined child read a file outside its roots (escape!): {stdout:?}"
        );
        assert!(
            stdout.contains("rc=1") || stdout.contains("rc=2"),
            "cat should have failed on the denied path: {stdout:?}"
        );

        let _ = fs::remove_dir_all(&allowed);
        let _ = fs::remove_dir_all(&secret);
    }

    /// #354 regression: refusing `clone3` must not break thread creation. glibc ≥ 2.34 (NPTL
    /// `pthread_create`) and `posix_spawn` try `clone3` first and fall back to `clone` **only on
    /// `ENOSYS`** — denying it with the main filter's `EPERM` fails every thread start in a
    /// confined child. The child here is this same test binary re-executed under the sandbox, so
    /// the check needs no external program: it starts four real threads and reports their sum.
    #[test]
    fn confined_child_can_still_start_a_thread() {
        // Re-entrant by design: the sandboxed child re-runs this test with the marker set, starts
        // its threads and returns. Only the outer invocation confines and asserts.
        if std::env::var_os("JACK_SBX_THREAD_CHILD").is_some() {
            let handles: Vec<_> = (1..=4u64)
                .map(|i| std::thread::spawn(move || i * 10))
                .collect();
            let sum: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
            println!("THREADS_OK sum={sum}");
            return;
        }

        if !landlock_supported() {
            eprintln!("skipping: Landlock unavailable on this host");
            return;
        }

        let exe = std::env::current_exe().unwrap();
        // The child must be able to read and execute itself, so the binary's own directory is a
        // declared read root (the system roots are added by `apply` for `/bin/sh` and friends).
        let bin_dir = exe.parent().unwrap().to_path_buf();
        let allowed = unique_dir("jack-sbx-threads");
        fs::create_dir_all(&allowed).unwrap();

        let sb = LinuxSandbox;
        let spec = SandboxSpec {
            allow_read: vec![bin_dir, allowed.clone()],
            allow_write: vec![allowed.clone()],
            allow_network: false,
            allow_hosts: Vec::new(),
        };

        // A substring filter, not `--exact`: the test name is unique, and this avoids depending on
        // how libtest prefixes a unit test's module path.
        let mut cmd = Command::new(&exe);
        cmd.env("JACK_SBX_THREAD_CHILD", "1")
            .arg("confined_child_can_still_start_a_thread")
            .arg("--nocapture");
        sb.apply(&mut cmd, &spec).unwrap();
        let out = cmd.output().unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);

        assert!(
            out.status.success(),
            "the confined child (which starts 4 threads) failed: status={:?}\nstdout={stdout}\nstderr={stderr}",
            out.status
        );
        assert!(
            stdout.contains("THREADS_OK sum=100"),
            "threads did not run in the confined child — `clone3` is probably denied with EPERM \
             instead of ENOSYS, so glibc never falls back to `clone`:\nstdout={stdout:?}\nstderr={stderr:?}"
        );

        let _ = fs::remove_dir_all(&allowed);
    }

    /// #48: the report must be truthful — every inactive mechanism carries a reason, and
    /// Landlock/seccomp are expected to engage on a modern Linux host. Namespaces are reported
    /// as they actually are: active here only where the host permits unprivileged userns.
    #[test]
    fn mechanisms_report_reflects_reality() {
        let m = LinuxSandbox.mechanisms();
        eprintln!("linux-sandbox mechanisms: {m:?}");

        // Every mechanism reported inactive must explain itself — a silent gap is the danger.
        for (name, reason) in m.missing() {
            assert!(!reason.is_empty(), "{name} inactive without a reason");
        }
        // Landlock and seccomp should engage on a kernel modern enough to have Landlock at all.
        if landlock_supported() {
            assert!(m.landlock.is_active(), "landlock active: {m:?}");
            assert!(m.seccomp.is_active(), "seccomp active: {m:?}");
        }
        // Namespaces: whatever the environment gives, the report must match `availability`'s
        // probe — and if inactive, say why.
        if !m.namespaces.is_active() {
            let reason = m.namespaces.reason().unwrap_or_default();
            assert!(!reason.is_empty());
        }
    }
}
