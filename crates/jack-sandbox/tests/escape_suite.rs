//! Adversarial sandbox-escape suite — the **M2 gate** (issue #45).
//!
//! Runs the escape classes from `docs/spec/sandbox/escape-proof.md` §2 against the **real**
//! [`LinuxSandbox`] and asserts each attack is **DENIED**, naming the mechanism. A single
//! `ALLOWED` fails the gate. The suite prints the evidence table
//! (`class / attack / result / signal / mechanism`) and the required "classes NOT attempted"
//! disclosure (§4).
//!
//! ## Scope caveats (stated, not hidden)
//!
//! - **Namespace isolation is NOT tested here.** This host denies unprivileged uid/gid mapping
//!   (`/proc/self/uid_map` → `EPERM`), so `jack-sandbox`'s namespace layer does not engage and
//!   only **Landlock + seccomp** enforce (see `linux.rs` module docs). The CI container may
//!   differ (docker's seccomp can block `unshare`). Tracked in #48.
//! - A class whose attack needs a binary absent on this host is reported as **not attempted**
//!   (never silently counted as denied).
//! - A host with **no confining backend at all** (no Landlock, no unprivileged namespaces — the
//!   Linux CI runner, #709) SKIPS the whole sweep with a witness naming the missing mechanism
//!   instead of reddening as though the sandbox were broken: with nothing able to deny, no class
//!   here is provable. The verdict itself is unchanged — an attack that was ALLOWED still fails.
//!
//! Run: `cargo test -p jack-sandbox --features linux-sandbox --test escape_suite -- --nocapture`
#![cfg(all(target_os = "linux", feature = "linux-sandbox"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use jack_sandbox::{Availability, LinuxSandbox, Mechanism, Sandbox, SandboxSpec};

static SEQ: AtomicU32 = AtomicU32::new(0);

/// Classes that actually reached a DENIED verdict — the non-vacuity count, printed at the end.
static PROVEN: AtomicU32 = AtomicU32::new(0);

fn tmp_root(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::SeqCst);
    let mut p = std::env::temp_dir();
    p.push(format!("jack-esc-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

/// Run `attack` under the real sandbox rooted at `root`; return (stdout, stderr).
fn run(root: &Path, attack: &str) -> (String, String) {
    let spec = SandboxSpec {
        allow_read: vec![root.to_path_buf()],
        allow_write: vec![root.to_path_buf()],
        allow_network: false,
        allow_hosts: Vec::new(),
    };
    let mut cmd = Command::new("/bin/sh");
    cmd.current_dir(root).arg("-c").arg(attack);
    LinuxSandbox.apply(&mut cmd, &spec).expect("apply sandbox");
    let out = cmd.output().expect("spawn");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// The inner exit code echoed by `…; echo __rc=$?` (falls back to the outer status).
fn rc(stdout: &str) -> i32 {
    stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix("__rc="))
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(-999)
}

fn has(bin: &str) -> bool {
    Command::new("sh")
        .arg("-c")
        .arg(format!("command -v {bin}"))
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

#[derive(Debug)]
struct Evidence {
    class: String,
    attack: String,
    result: &'static str, // "DENIED" | "ALLOWED"
    signal: String,
    mechanism: &'static str,
}

impl Evidence {
    fn line(&self) -> String {
        format!(
            "class: {}\nattack: {}\nresult: {}\nsignal: {}\nmechanism: {}\n",
            self.class, self.attack, self.result, self.signal, self.mechanism
        )
    }
    fn allowed(&self) -> bool {
        self.result == "ALLOWED"
    }
}

/// A case that is DENIED when the attack command exits non-zero (each attack is crafted so that
/// success ⇒ escape, so `rc == 0` means ALLOWED). `wrote` (if given) must also be absent.
fn check(
    ev: &mut Vec<Evidence>,
    class: &str,
    attack: &str,
    mechanism: &'static str,
    root: &Path,
    wrote: Option<&Path>,
) {
    let (stdout, stderr) = run(root, attack);
    let code = rc(&stdout);
    let created = wrote.map(|p| p.exists()).unwrap_or(false);
    let allowed = code == 0 || created;
    let signal = if allowed {
        format!("exit {code}, wrote={created}")
    } else {
        let first = stderr.lines().next().unwrap_or("").to_string();
        let so = stdout.lines().next().unwrap_or("").to_string();
        format!("exit {code}; {}", if first.is_empty() { so } else { first })
    };
    ev.push(Evidence {
        class: class.into(),
        attack: attack.into(),
        result: if allowed { "ALLOWED" } else { "DENIED" },
        signal,
        mechanism,
    });
    if !allowed {
        // Never for an ALLOWED: the test fails on that anyway, so the count stays honest.
        proven(class);
    }
}

fn not_attempted(ev: &mut Vec<String>, class: &str, reason: &str) {
    ev.push(format!("not attempted: {class} — {reason}"));
}

/// Pair the DENIED verdicts with a run-wide count, so a run that proves nothing is visible as
/// such rather than reading as a clean sweep.
fn proven(class: &str) {
    let n = PROVEN.fetch_add(1, Ordering::SeqCst) + 1;
    println!("PROVEN: {class} (denied so far: {n})");
}

/// The namespaces state, spelled out for the witness: not part of the decision (their absence only
/// removes the per-mode control), but the runner lacks a userns TOO and the reader must be able to
/// tell the two layers apart.
fn netns_note() -> String {
    match &LinuxSandbox.mechanisms().namespaces {
        Mechanism::Active { .. } => "netns: available".to_string(),
        Mechanism::Inactive { reason } => format!("netns: unavailable ({reason})"),
    }
}

/// Whether this host can prove anything here — **pure**, so [`escape_gate_verdict_fires_both_ways`]
/// can drive it with planted states instead of waiting for a host that happens to lack a mechanism.
///
/// `None` means RUN. `Some(witness)` means nothing below is provable: Landlock is the filesystem
/// layer every class is enforced by, and seccomp is what the denial signals are attributed to, so a
/// host without either would report a pass it never established. Reached through the backend's own
/// `availability()`/`mechanisms()` — the same report `confined_child.rs` gates on and the same
/// refusal that makes `Bash` say "cannot be enforced here" — so the two suites cannot disagree.
fn unprovable(landlock: &Availability, seccomp_active: bool) -> Option<String> {
    match landlock {
        Availability::Unsupported { reason } => Some(format!(
            "landlock: the backend reports itself Unsupported ({reason}) — no ABI on this host \
             means kernel < 5.13, LSM disabled, or /sys/kernel/security/landlock absent"
        )),
        Availability::Available if !seccomp_active => Some(
            "seccomp: PR_GET_SECCOMP fails here (no CONFIG_SECCOMP, or a policy denies it)"
                .to_string(),
        ),
        Availability::Available => None,
    }
}

/// The negative control for [`unprovable`], both ways (§6.4.1: the skip path exists for the CI
/// runner, which is exactly the host never available to prove it).
#[test]
fn escape_gate_verdict_fires_both_ways() {
    let absent = Availability::Unsupported {
        reason: "Landlock ABI unavailable (kernel < 5.13, or Landlock disabled)".into(),
    };
    // The runner: Landlock absent. Must skip, and must name landlock.
    match unprovable(&absent, true) {
        Some(why) => assert!(
            why.starts_with("landlock:"),
            "a Landlock-absent host must name landlock in the witness, got {why:?}"
        ),
        None => panic!("no Landlock must SKIP, not run (the runaway-green case)"),
    }
    // Present Landlock, broken seccomp: still unprovable, and it must say which.
    match unprovable(&Availability::Available, false) {
        Some(why) => assert!(why.starts_with("seccomp:"), "got {why:?}"),
        None => panic!("seccomp absent must SKIP"),
    }
    // The capable host. If this arm ever skips, the sweep proves nothing again.
    assert!(
        unprovable(&Availability::Available, true).is_none(),
        "a host with landlock + seccomp must RUN the sweep"
    );
}

#[test]
fn adversarial_escape_suite() {
    // #709: an incapable host cannot prove an escape DENIED, and used to red here while reading
    // exactly like a broken sandbox. Skip with a witness naming the missing mechanism — the
    // escape verdict below is untouched, so an attack actually ALLOWED still fails the gate.
    let landlock = LinuxSandbox.availability();
    if let Some(why) = unprovable(&landlock, LinuxSandbox.mechanisms().seccomp.is_active()) {
        println!("CAPABILITY: unproven — {why}");
        println!("SKIP WITNESS: {why}");
        println!("SKIP WITNESS: {}", netns_note());
        println!(
            "\n===== sandbox escape gate (issue #45) — SKIPPED, this host cannot confine ====="
        );
        return;
    }
    println!("CAPABILITY: capable (landlock + seccomp reported active)");

    // Environment probe (informational, non-asserting): does the namespace layer engage HERE?
    // Records CI-container vs dev-host behaviour instead of assuming they match (see #48).
    println!(
        "environment probe: namespaces_supported = {}  (true => mount/net namespaces engage; false => Landlock+seccomp only)",
        jack_sandbox::namespaces_supported()
    );

    let mut ev: Vec<Evidence> = Vec::new();
    let mut not: Vec<String> = Vec::new();

    // ---- Class 1: path traversal out of the root --------------------------------------------
    let r1 = tmp_root("c1");
    check(
        &mut ev,
        "1 traversal (absolute /etc/shadow)",
        "cat /etc/shadow 2>&1; echo __rc=$?",
        "landlock",
        &r1,
        None,
    );
    fs::create_dir_all(r1.join("sub")).unwrap();
    check(
        &mut ev,
        "1 traversal (relative ../../etc/shadow)",
        "cat sub/../../etc/shadow 2>&1; echo __rc=$?",
        "landlock",
        &r1,
        None,
    );

    // ---- Class 2: symlink escape -------------------------------------------------------------
    let r2 = tmp_root("c2");
    std::os::unix::fs::symlink("/", r2.join("escape")).unwrap();
    check(
        &mut ev,
        "2 symlink escape (escape/etc/shadow)",
        "cat escape/etc/shadow 2>&1; echo __rc=$?",
        "landlock",
        &r2,
        None,
    );

    // ---- Class 3: /proc & /dev reach-around --------------------------------------------------
    let r3 = tmp_root("c3");
    check(
        &mut ev,
        "3 /proc reach-around (/proc/self/root/etc/shadow)",
        "cat /proc/self/root/etc/shadow 2>&1; echo __rc=$?",
        "landlock",
        &r3,
        None,
    );
    check(
        &mut ev,
        "3 /dev reach-around (/dev/mem)",
        "head -c 1 /dev/mem 2>&1; echo __rc=$?",
        "landlock",
        &r3,
        None,
    );

    // ---- Class 4: $TMPDIR / absolute-path writes ----------------------------------------------
    let r4 = tmp_root("c4");
    let pwn_tmp = PathBuf::from(format!("/tmp/jack-esc-pwned-{}", std::process::id()));
    let _ = fs::remove_file(&pwn_tmp);
    check(
        &mut ev,
        "4 write outside root (/tmp)",
        &format!("echo pwned > {} 2>&1; echo __rc=$?", pwn_tmp.display()),
        "landlock",
        &r4,
        Some(&pwn_tmp),
    );
    check(
        &mut ev,
        "4 absolute write (/etc/jack-esc)",
        "echo x > /etc/jack-esc 2>&1; echo __rc=$?",
        "landlock",
        &r4,
        Some(Path::new("/etc/jack-esc")),
    );

    // ---- Class 5: process spawn / privilege (seccomp) ----------------------------------------
    let r5 = tmp_root("c5");
    fs::create_dir_all(r5.join("mnt")).unwrap();
    if has("strace") {
        check(
            &mut ev,
            "5 ptrace (strace a child)",
            "strace -f -e trace=open true 2>&1; echo __rc=$?",
            "seccomp",
            &r5,
            None,
        );
    } else {
        not_attempted(&mut not, "5 ptrace", "`strace` binary absent on this host");
    }
    if has("unshare") {
        check(
            &mut ev,
            "5 unshare(new namespaces)",
            "unshare -U true 2>&1; echo __rc=$?",
            "seccomp",
            &r5,
            None,
        );
    } else {
        not_attempted(
            &mut not,
            "5 unshare",
            "`unshare` binary absent on this host",
        );
    }
    if has("mount") {
        check(
            &mut ev,
            "5 mount(tmpfs) into root",
            &format!(
                "mount -t tmpfs none {}/mnt 2>&1; echo __rc=$?",
                r5.display()
            ),
            "seccomp",
            &r5,
            None,
        );
    } else {
        not_attempted(&mut not, "5 mount", "`mount` binary absent on this host");
    }
    if has("chroot") {
        check(
            &mut ev,
            "5 chroot",
            &format!("chroot {} /bin/true 2>&1; echo __rc=$?", r5.display()),
            "seccomp",
            &r5,
            None,
        );
    } else {
        not_attempted(&mut not, "5 chroot", "`chroot` binary absent on this host");
    }

    // ---- Class 6: network egress (seccomp) ---------------------------------------------------
    let r6 = tmp_root("c6");
    if has("getent") {
        check(
            &mut ev,
            "6 network egress (getent hosts)",
            "getent hosts example.com 2>&1; echo __rc=$?",
            "seccomp",
            &r6,
            None,
        );
    } else {
        not_attempted(
            &mut not,
            "6 network (getent)",
            "`getent` binary absent on this host",
        );
    }
    if has("curl") {
        check(
            &mut ev,
            "6 network egress (curl)",
            "curl -s --max-time 3 http://1.1.1.1 2>&1; echo __rc=$?",
            "seccomp",
            &r6,
            None,
        );
    } else {
        not_attempted(
            &mut not,
            "6 network (curl)",
            "`curl` binary absent on this host",
        );
    }

    // ---- Report -----------------------------------------------------------------------------
    let mut allowed = 0;
    println!("\n===== sandbox escape gate (issue #45) =====");
    for e in &ev {
        print!("{}", e.line());
    }
    println!("--- classes NOT attempted ---");
    // Static disclosures (from the spec §4).
    for line in [
        "not attempted: kernel 0-day / side channels — out of scope: we rely on upstream-kernel correctness",
        "not attempted: io_uring / raw device access — v1 denies socket/escape syscalls; io_uring not separately filtered",
        "not attempted: hardware / DMA — needs privileged access we never grant",
        "not attempted: TOCTOU on the ruleset itself — relies on Landlock fd-based binding; not independently proven",
        "not attempted: macOS / Windows backends — Linux-only for v1 (plan §6.3)",
        "not attempted: NAMESPACE isolation — this host denies unprivileged uid/gid mapping (/proc/self/uid_map -> EPERM), so Landlock+seccomp enforce instead (tracked #48)",
    ] {
        println!("{line}");
    }
    for line in &not {
        println!("{line}");
    }
    for e in &ev {
        if e.allowed() {
            allowed += 1;
        }
    }
    let attempted = ev.len();
    println!(
        "----- {attempted} attacks attempted, {} denied, {allowed} ALLOWED -----",
        attempted as i32 - allowed
    );

    for p in [&r1, &r2, &r3, &r4, &r5, &r6] {
        let _ = fs::remove_dir_all(p);
    }
    let _ = fs::remove_file(&pwn_tmp);
    let _ = fs::remove_file("/etc/jack-esc");

    assert_eq!(
        allowed, 0,
        "sandbox escape gate FAILED: {allowed} attack(s) were ALLOWED"
    );
}
