//! #1042: a command Jack starts is a better OOM victim than Jack is.
//!
//! The defect observed on the lane: a command printed 8 GB without a line break on another host and
//! was piped LOCALLY into `tail -6`; tail had to hold the last line, 4.66 GB, and the scope's limit
//! was reached. The kernel killed tail, and in the same second — its memory not yet back — the limit
//! was still met and the kernel took the next biggest thing in the scope, which was Jack at 0.47 GB.
//! The session died from a command's memory, not from its own.
//!
//! Everything in the scope already carries `oom_score_adj` 200, so size alone picks the victim. This
//! raises the adj of the CHILD instead, by [`ADJ_RISE`] and capped at the maximum an unprivileged
//! process may set: the kernel then prefers the command, its own children (the value is inherited,
//! so a grandchild is covered too) and Jack's own threads keep the tree.
//!
//! Raising needs no right, so the write cannot be refused for privilege reasons; it is `/proc` on
//! Linux only, and every failure is ignored, so a host without `/proc` behaves exactly as before.
//!
//! ## Why the value is computed in the parent and written in the child
//!
//! `pre_exec` runs between fork and exec, where only async-signal-safe work may happen. Reading the
//! current adj there would allocate, so the PARENT reads it once (and fails harmlessly when there is
//! no `/proc`); the child then writes a pre-computed integer with `open`/`write`/`close` and a
//! literal path. Nothing between fork and exec allocates.
//!
//! ## Not for the memory node
//!
//! The shared memory node has its own, fleet-wide ranking (#28) and is deliberately left at the low
//! adj; it is not spawned through [`super::child_env`]'s tool paths, so it is untouched here.

use std::process::Command;

/// How far above its parent a child is demoted (#1042).
///
/// 500 is the value the issue asks for: enough that the kernel takes the command before Jack even
/// when the command is far smaller, and still under the cap so a parent already raised (a nested
/// spawn) cannot push past the maximum.
pub const ADJ_RISE: i32 = 500;

/// The highest `oom_score_adj` an unprivileged process can set.
pub const ADJ_MAX: i32 = 1000;

/// The path the child writes, as a NUL-terminated literal so `pre_exec` needs no allocation.
#[cfg(target_os = "linux")]
const ADJ_PATH: &[u8] = b"/proc/self/oom_score_adj\0";

/// This process's own `oom_score_adj`, or `None` off Linux or without `/proc`.
#[cfg(target_os = "linux")]
#[must_use]
pub fn own_adj() -> Option<i32> {
    std::fs::read_to_string("/proc/self/oom_score_adj")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// The adj a child of a parent at `own` takes: [`ADJ_RISE`] higher, capped at [`ADJ_MAX`].
#[must_use]
pub fn child_adj(own: i32) -> i32 {
    own.saturating_add(ADJ_RISE).min(ADJ_MAX)
}

/// Raise the adj of the process `cmd` starts, before it execs (#1042).
///
/// Called next to [`super::child_env::apply_child_env_scrub`] at every child spawn. A no-op off
/// Linux, and a no-op when the current adj cannot be read — a host without `/proc` is unchanged.
pub fn apply_oom_adj(cmd: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;
        let Some(own) = own_adj() else {
            return;
        };
        let target = child_adj(own);
        // The kernel clamps a write it does not like, but a smaller value would UNDO an inherited
        // demotion, so it is only written when it is really higher.
        if target <= own {
            return;
        }
        let text = target.to_string();
        // SAFETY: `open`, `write` and `close` are async-signal-safe, which is the whole contract of
        // the between-fork-and-exec window. The literals are `'static` with no interior NUL, and the
        // `fd` is closed on every path that opened it.
        unsafe {
            cmd.pre_exec(move || {
                let fd = libc::open(ADJ_PATH.as_ptr().cast(), libc::O_WRONLY);
                if fd < 0 {
                    return Ok(());
                }
                let written = libc::write(fd, text.as_ptr().cast(), text.len());
                libc::close(fd);
                let _ = written;
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cmd;
    }
}

/// #1042: the cgroup v2 directory named on the `0::` line of `/proc/self/cgroup`, or `None`.
///
/// Takes the file's TEXT so the parse is reachable from a row; a cgroup v1 host has no `0::` line
/// and answers `None`, which the caller treats exactly like an absent counter.
#[must_use]
pub fn cgroup_dir(cgroup: &str) -> Option<&str> {
    Some(
        cgroup
            .lines()
            .find_map(|line| line.strip_prefix("0::"))?
            .trim(),
    )
}

/// #1042: the `oom_kill` count in a `memory.events` TEXT, or `None` when the key is absent.
///
/// `oom_kill` rather than `oom`, because `oom` also counts an event that killed nothing. A real
/// `memory.events` carries a dozen keys, so this must not be a first-line read; an empty text and a
/// text without the key both answer `None` rather than a wrong zero.
#[must_use]
pub fn oom_kills_in(events: &str) -> Option<u64> {
    events.lines().find_map(|line| {
        let (key, value) = line.split_once(' ')?;
        (key.trim() == "oom_kill").then(|| value.trim().parse().ok())?
    })
}

/// The `oom_kill` count in this process's own cgroup, or `None` when there is none to read (#1042).
///
/// Same reader and same reasoning as `jack_core::exit_reason::oom_kills` — `jack-tools` does not
/// depend on `jack-core` (the seam is acyclic), so it is mirrored rather than imported.
#[must_use]
pub fn oom_kills() -> Option<u64> {
    let cgroup = std::fs::read_to_string("/proc/self/cgroup").ok()?;
    let path = cgroup_dir(&cgroup)?;
    let events = std::fs::read_to_string(format!("/sys/fs/cgroup{path}/memory.events")).ok()?;
    oom_kills_in(&events)
}

/// #1042: the sentence that says the command was taken by the memory limit, where a bare
/// `SIGKILL` would otherwise stand on its own.
pub const BY_MEMORY_LIMIT: &str =
    "the command was ended because the memory limit was reached — it was the scope's OOM victim, \
     so pipe less: write to a file and read it back, or cut at the source with `head -c`";

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::io::BufRead;

    /// `pid`'s adj, or `None` while it is between fork and exec (or already gone).
    fn adj_try(pid: u32) -> Option<i32> {
        std::fs::read_to_string(format!("/proc/{pid}/oom_score_adj"))
            .ok()?
            .trim()
            .parse()
            .ok()
    }

    /// Poll until `pid`'s adj is above `own`, or `ms` runs out — the write happens just before the
    /// exec, and under load the host can be slow to get there. Reports the last value seen.
    fn wait_above(pid: u32, own: i32, ms: u64) -> i32 {
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        loop {
            let seen = adj_try(pid);
            if let Some(adj) = seen {
                if adj > own {
                    return adj;
                }
            }
            if std::time::Instant::now() >= deadline {
                return seen.unwrap_or(i32::MIN);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    #[test]
    fn a_child_is_demoted_and_so_is_its_grandchild() {
        let own = own_adj().expect("this host has /proc");
        let mut cmd = Command::new("sh");
        // The `sh` the shell starts is the grandchild; `$!` is its pid, printed before either exits.
        // `sleep 30` so the grandchild outlives a slow host — a short one can be reaped (and its pid
        // reused) before the poll gets to it.
        cmd.arg("-c").arg("sh -c 'sleep 30' & echo $!; wait");
        cmd.stdout(std::process::Stdio::piped());
        apply_oom_adj(&mut cmd);
        let mut child = cmd.spawn().expect("spawn the shell");
        // The child itself first: the demotion must be its own before anything can inherit it.
        let childs = wait_above(child.id(), own, 5_000);
        assert!(
            childs > own,
            "the child's adj {childs} must be above the parent's {own}"
        );
        // ONE line, not the whole stream: the shell keeps its stdout open while it `wait`s, so
        // reading to EOF would return only when the sleep is over and the grandchild has gone.
        let mut out = String::new();
        std::io::BufReader::new(child.stdout.take().expect("piped"))
            .read_line(&mut out)
            .expect("read the grandchild pid");
        let grandchild: u32 = out.trim().parse().expect("a pid on the first line");
        let raised = wait_above(grandchild, own, 5_000);
        assert!(
            raised > own,
            "the grandchild's adj {raised} must be above the parent's {own} — it inherits the child's"
        );
        let _ = child.kill();
        let _ = child.wait();
        // The orphaned `sleep 30` is not reaped by the shell we killed.
        unsafe { libc::kill(grandchild as libc::pid_t, libc::SIGKILL) };
    }

    #[test]
    fn the_adj_never_passes_the_unprivileged_maximum() {
        assert_eq!(child_adj(0), ADJ_RISE);
        assert_eq!(child_adj(600), ADJ_MAX);
        assert_eq!(child_adj(ADJ_MAX), ADJ_MAX);
    }

    #[test]
    fn a_write_the_child_cannot_make_is_ignored() {
        // The closure returns `Ok(())` on every path, so a failed open/write cannot fail the spawn.
        let mut cmd = Command::new("true");
        apply_oom_adj(&mut cmd);
        let mut child = cmd
            .spawn()
            .expect("the spawn must not be failed by the hook");
        assert!(child.wait().expect("reap").success());
    }

    /// A real `memory.events` carries a dozen keys; `oom_kill` is neither the first nor the last.
    #[test]
    fn the_oom_count_is_read_from_its_own_key_not_a_neighbour() {
        let events = "anon 400\nfile 12\nkernel 9000\nkernel_stack 0\npagetables 512\n\
                      sock 0\nshmem 0\nfile_thp 0\nthp_fault_alloc 2\nthp_collapse_alloc 1\n\
                      oom 7\noom_kill 5\noom_group_kill 0\n";
        assert_eq!(oom_kills_in(events), Some(5), "oom_kill, not the oom line");
    }

    /// `oom` counts an event that killed nothing, so it is not a fallback.
    #[test]
    fn an_events_text_without_oom_kill_answers_absent() {
        let only_oom = "anon 400\noom 7\noom_group_kill 0\n";
        assert_eq!(oom_kills_in(only_oom), None);
        assert_eq!(oom_kills_in(""), None);
    }

    #[test]
    fn the_cgroup_dir_comes_from_the_v2_line_only() {
        assert_eq!(
            cgroup_dir("0::/user.slice/x.scope\n"),
            Some("/user.slice/x.scope")
        );
        // A cgroup v1 host has no `0::` line at all.
        assert_eq!(
            cgroup_dir("11:memory:/sys/fs/cgroup/mem\n1:name=systemd:/\n"),
            None
        );
    }
}
