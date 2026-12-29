//! The waits the live session is holding, for the `vitals` active-waits row (#91 shape 6).
//!
//! Shape 6 is the one the operator caught from OUTSIDE: a session idle at the prompt behind an
//! unfinished wait is indistinguishable from a wedged one, because nothing on screen names the wait
//! or its age. The row names both, so the state is legible without a supervisor watching.
//!
//! # Why the store lives here and not in `jack-cli`
//!
//! The row's checker (`vitals`) is compiled unconditionally — it must exist in the default build a
//! user and the fleet run. The feed was originally a publish from the TUI's idle loop, and
//! `interactive` is `#[cfg(feature = "tui")]`; so in every non-`tui` leg the publisher was not
//! compiled at all and the row was permanently SKIP. Worse, "only while idle" meant a turn never
//! published, which is exactly when a wait is most worth seeing.
//!
//! So the store sits beside the thing it describes: the waits are REGISTERED by the registry that
//! owns them (a watch arming, a shell going background, a monitor starting), and each registration
//! and its terminal transition enters and leaves here. `jack-tools` is unconditionally compiled, so
//! a headless `-p` run feeds the row exactly as a TUI session does.
//!
//! `None` (no session registered) stays distinct from `Some(vec![])` (a registered session with
//! nothing outstanding): a standalone `jack vitals` SKIPs rather than claiming a quiet session it
//! cannot see.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// One held wait: what kind, its id, its label, when it began, and (when it has one) the process
/// group that keeps it alive.
#[derive(Clone, Debug)]
struct Wait {
    kind: &'static str,
    id: String,
    what: String,
    since: u64,
    /// The wait's process group, or `None` for a wait with no process of its own. #330: this is what
    /// lets a wait be reaped by liveness instead of only by its own terminal transition.
    group: Option<u32>,
}

static ACTIVE: Mutex<Option<Vec<Wait>>> = Mutex::new(None);

fn epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

fn with<R>(f: impl FnOnce(&mut Option<Vec<Wait>>) -> R) -> R {
    let mut slot = ACTIVE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    f(&mut slot)
}

/// A session exists in this process. Turns `None` into `Some(vec![])`, so a session that is holding
/// nothing reads as a PASS instead of the standalone-SKIP. Idempotent.
pub fn session_registered() {
    with(|slot| {
        if slot.is_none() {
            *slot = Some(Vec::new());
        }
    });
}

/// #1044: start a test from an EMPTY wait set. This registry is process-global, so a row left by
/// one test would be named by the next press.
#[doc(hidden)]
pub fn reset_for_test() {
    with(|slot| *slot = Some(Vec::new()));
}

/// A wait has begun. `kind` is the row's prefix (`watch`, `monitor`, `agent`); `id` keys it so the
/// matching [`settled`] removes exactly this one. `group` is the wait's process group where it has
/// one, so [`sweep`] can reap the entry by liveness as well as by its terminal transition.
pub fn armed(kind: &'static str, id: &str, what: String, group: Option<u32>) {
    session_registered();
    with(|slot| {
        let Some(waits) = slot else { return };
        if waits.iter().any(|w| w.id == id) {
            return;
        }
        waits.push(Wait {
            kind,
            id: id.to_string(),
            what,
            since: epoch_secs(),
            group,
        });
    });
}

/// The wait with `id` ended (settled, stopped, or finished however). Unknown ids are a no-op.
pub fn settled(id: &str) {
    with(|slot| {
        if let Some(waits) = slot {
            waits.retain(|w| w.id != id);
        }
    });
}

/// #1044 point 1: one held wait as the press reads it, where the sentence needs what it was.
pub struct HeldWait {
    /// The wait's own id, so the press can note it as ended before it kills it.
    pub id: String,
    /// The row's prefix — `watch`, `monitor` or `agent`.
    pub kind: &'static str,
    /// What was armed: a watch's description, a background shell's description.
    pub what: String,
    /// Whole seconds it had been held when the press read it.
    pub secs: u64,
    /// The wait's process group, where it has one. A press matches a live foreground command to the
    /// wait it belongs to through the group of that command's PARENT (see
    /// [`crate::bash::foreground_owner`]), so a helper's own command is folded into the helper's row
    /// instead of standing beside it as a second one.
    pub group: Option<u32>,
}

/// #1044 point 1: every held wait, with what it is.
///
/// The registry does not hold these: a lead's own foreground command and a helper's are process
/// groups here, and a monitor is armed here too. A press that only read the registry filled no fact
/// for them and then said "nothing was running" over a command that was running. Read before the
/// kill, like every other liveness read — a wait's own terminal transition clears it.
#[must_use]
pub fn held() -> Vec<HeldWait> {
    let now = epoch_secs();
    with(|slot| {
        slot.as_ref()
            .map(|waits| {
                waits
                    .iter()
                    .map(|wait| HeldWait {
                        id: wait.id.clone(),
                        kind: wait.kind,
                        what: wait.what.clone(),
                        secs: now.saturating_sub(wait.since),
                        group: wait.group,
                    })
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// #1044 point 3: the ids of EVERY held wait, with or without a process group.
///
/// [`killable_ids`] answers "what will the kill actually end", which is the right question for
/// noting and killing but the wrong one for COUNTING: a watch is armed at its registry push and only
/// forks its command a moment later, so there is a window in which it is live and has no group yet.
/// A key landing in that window said `nothing is running` over a command that was just starting.
///
/// Read before the press's cancel, like every other liveness read — a wait's own terminal transition
/// clears it.
#[must_use]
pub fn live_ids() -> Vec<String> {
    with(|slot| {
        slot.as_ref()
            .map(|waits| waits.iter().map(|w| w.id.clone()).collect())
            .unwrap_or_default()
    })
}

/// #942 v2 point 5: the ids of held waits that HAVE a process group — the ones [`kill_live_children`]
/// ends. The key notes these before it kills, so the report a killed shell group owes is recognised
/// as one the key ended instead of arriving unheld and opening the turn the stop was meant to hold
/// back. Read BEFORE the kill: the report can land while the SIGKILLs are still going out.
#[cfg(unix)]
#[must_use]
pub fn killable_ids() -> Vec<String> {
    with(|slot| {
        slot.as_ref()
            .map(|waits| {
                waits
                    .iter()
                    .filter(|w| w.group.is_some())
                    .map(|w| w.id.clone())
                    .collect()
            })
            .unwrap_or_default()
    })
}

/// #330: bind a process group to a wait that was armed before the group existed.///
/// A watch is armed at the registry push but can only fork its command on its supervisor thread a
/// moment later, so it has no group to arm with. Attaching one makes the entry reapable by
/// [`sweep`]; without it a watch whose command died with no verdict would be counted forever.
pub fn attached(id: &str, group: u32) {
    with(|slot| {
        let Some(waits) = slot else { return };
        if let Some(wait) = waits.iter_mut().find(|w| w.id == id) {
            wait.group = Some(group);
        }
    });
}

/// #330: whether `group` still has a running member. A zombie is gone: its exit path has already
/// closed what it held, so the wait it stood for can no longer produce anything.
///
/// A wait with no group answers `true` — it is not reapable by liveness, so only its own terminal
/// transition may remove it, and a sweep that dropped it would lose it while it still held.
#[cfg(unix)]
pub fn group_alive(group: u32) -> bool {
    // SAFETY: signal 0 only probes the group; ESRCH (last_os_error) is the one definitive answer.
    let rc = unsafe { libc::kill(-(group as libc::pid_t), 0) };
    if rc == 0 {
        return true;
    }
    std::io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH)
}

#[cfg(not(unix))]
fn group_alive(_group: u32) -> bool {
    true
}

/// #330: drop every wait whose process group has finished, and say how many went.
///
/// This is the BACKSTOP, not the primary path. Every wait is settled by its own terminal transition
/// — a shell's reaper, a monitor's exit event, a watch's verdict — and that is what normally clears
/// it. The sweep exists for the transitions that never ran: a `nohup … &` launcher whose group dies
/// while the session's own thread sleeps elsewhere, or a `SIGKILL`ed helper, both leave an entry
/// that nothing will ever post. Without it the row counts waits that cannot produce anything, which
/// is exactly the operator's "28 monitors" that were not running (#330).
///
/// Live entries are untouched, so a sweep is safe to run on any cadence.
#[must_use]
pub fn sweep() -> usize {
    with(|slot| {
        let Some(waits) = slot else { return 0 };
        let before = waits.len();
        waits.retain(|w| w.group.is_none_or(group_alive));
        before - waits.len()
    })
}

/// #330: whether ANY held wait has a finished process group, without mutating the store.
///
/// A renderer asks this cheap question every frame and only runs the real [`sweep`] when it says
/// yes, so an idle session does not scan `/proc` (or signal 0) on every paint.
#[must_use]
pub fn any_dead() -> bool {
    with(|slot| {
        slot.as_ref().is_some_and(|waits| {
            waits
                .iter()
                .any(|w| w.group.is_some_and(|group| !group_alive(group)))
        })
    })
}

/// #330: how many waits of `kind` are still held. The footer and `vitals` both read this, so the
/// bar and the health row cannot disagree about what is running.
#[must_use]
pub fn live_count(kind: &str) -> usize {
    with(|slot| {
        slot.as_ref()
            .map_or(0, |waits| waits.iter().filter(|w| w.kind == kind).count())
    })
}

/// Everything currently held, as `(what it is waiting on, seconds held)` — or `None` when no session
/// has registered in this process.
#[must_use]
pub fn snapshot() -> Option<Vec<(String, u64)>> {
    let now = epoch_secs();
    with(|slot| {
        slot.as_ref().map(|waits| {
            waits
                .iter()
                .map(|w| {
                    (
                        format!("{} {}", w.kind, w.what),
                        now.saturating_sub(w.since),
                    )
                })
                .collect()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serializes this module's tests against each other. The store is ONE process-global
    /// `Mutex<Option<Vec<Wait>>>`; a concurrent `sweep()` here could reap a wait another test armed
    /// before that test counted it (#566). Tests elsewhere in the binary (`bash.rs`) also sweep it
    /// and cannot take this lock, so the sweep test states its proof in an OUTCOME that tolerates
    /// that interleaving rather than in its own sweep's return count.
    static STORE_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        STORE_SERIAL
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The store is process-global, so each test uses its own id and reads the shared set.
    #[test]
    fn an_armed_wait_shows_with_its_kind_and_disappears_when_settled() {
        let _serial = serial();
        armed("watch", "test-arm", "CI jobs for the MR".to_string(), None);
        let shown = snapshot().expect("a session is registered");
        assert!(
            shown
                .iter()
                .any(|(what, _)| what == "watch CI jobs for the MR"),
            "the wait is named in the row: {shown:?}"
        );
        settled("test-arm");
        let after = snapshot().expect("still registered");
        assert!(
            !after
                .iter()
                .any(|(what, _)| what.contains("CI jobs for the MR")),
            "a settled wait is gone: {after:?}"
        );
    }

    #[test]
    fn registering_a_session_with_no_waits_is_some_not_none() {
        let _serial = serial();
        session_registered();
        assert!(
            snapshot().is_some(),
            "a registered session PASSes on an empty row instead of SKIPping"
        );
    }

    #[test]
    fn arming_twice_on_one_id_lists_it_once() {
        let _serial = serial();
        armed("monitor", "test-dup", "the deploy log".to_string(), None);
        armed("monitor", "test-dup", "the deploy log".to_string(), None);
        let shown = snapshot().expect("registered");
        assert_eq!(
            shown
                .iter()
                .filter(|(w, _)| w.contains("the deploy log"))
                .count(),
            1,
            "{shown:?}"
        );
        settled("test-dup");
    }

    /// #330: a wait whose process group has ended is reaped by the sweep, and one still running is
    /// kept. This is the backstop for the transitions that never run — the whole leak in the issue.
    ///
    /// The "dead" group is a real one this test starts and reaps, not a guessed id, so the probe is
    /// exercised end to end. `bash -c :` in its own group is gone within a moment.
    ///
    /// `process_group(0)` is load-bearing: `group_alive` probes `kill(-gid, 0)`, so a child left in
    /// the test harness's own group answers for the TEST BINARY, not itself — every wait then reads
    /// as live and the sweep drops nothing. Each child is made its own group leader, exactly as the
    /// product does.
    ///
    /// #566: the store is ONE process-global set shared with the rest of this test binary, and a
    /// sibling's `sweep()` — `bash.rs` polls its own in a loop — can reap this test's dead entry
    /// before this test's sweep counts it. So the assertions are on the OUTCOME (the dead wait is
    /// not counted, the live one is) with a bounded retry, never on this sweep's own return count.
    #[cfg(unix)]
    #[test]
    fn a_swept_wait_whose_group_ended_is_dropped_and_a_live_one_is_kept() {
        let _serial = serial();
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut dead = Command::new("bash")
            .arg("-c")
            .arg("exit 0")
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the doomed group");
        let dead_group = dead.id();
        let mut live = Command::new("bash")
            .arg("-c")
            .arg("sleep 30")
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the live group");
        let live_group = live.id();
        // The live wait is armed BEFORE the sweep loop so the sweep below is exposed to it and its
        // survival is a real assertion, not something armed after the fact (#566).
        armed(
            "agent",
            "test-sweep-live",
            "the live one".to_string(),
            Some(live_group),
        );
        // Reap the doomed one and let the kernel make its group answer ESRCH BEFORE anything is
        // armed, so the sweep below always judges a group that is already gone and this test never
        // depends on the kernel catching up mid-assertion (#566).
        let _ = dead.wait();
        let gone_by = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while group_alive(dead_group) {
            assert!(
                std::time::Instant::now() < gone_by,
                "the reaped group {dead_group} still answers kill(-gid, 0) after 5s: something else \
                 is still a member of it"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // #566: re-arm and re-sweep until this test OBSERVES the doomed wait go from listed to
        // gone, so a sibling test's sweep taking the entry first is a retry rather than a false
        // pass or a false failure. `armed` de-dupes by id, so re-arming an entry that is still
        // listed changes nothing. The wait is bounded and its failure names what it saw.
        let swept_by = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            armed(
                "agent",
                "test-sweep-dead",
                "the doomed one".to_string(),
                Some(dead_group),
            );
            let listed_before = snapshot()
                .expect("registered")
                .iter()
                .any(|(w, _)| w.contains("the doomed one"));
            let swept = sweep();
            let shown = snapshot().expect("registered");
            let listed_after = shown.iter().any(|(w, _)| w.contains("the doomed one"));
            if listed_before && !listed_after {
                break;
            }
            assert!(
                std::time::Instant::now() < swept_by,
                "the doomed wait (group {dead_group}) was not observed going from listed to \
                 dropped in 5s — listed_before={listed_before}, listed_after={listed_after}, the \
                 sweep dropped {swept}: {shown:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(
            group_alive(live_group),
            "the live group {live_group} ended while the test ran, so keeping it would prove nothing"
        );
        let shown = snapshot().expect("registered");
        assert!(
            shown.iter().any(|(w, _)| w.contains("the live one")),
            "a wait whose group is running is kept: {shown:?}"
        );
        settled("test-sweep-dead");
        settled("test-sweep-live");
        let _ = live.kill();
        let _ = live.wait();
    }

    /// #330: a wait with no group is never swept — only its own terminal transition may remove it,
    /// so a sweep can run at any cadence without losing it.
    #[test]
    fn a_wait_with_no_group_survives_a_sweep() {
        let _serial = serial();
        armed(
            "watch",
            "test-sweep-groupless",
            "a file nobody writes".to_string(),
            None,
        );
        let _ = sweep();
        let shown = snapshot().expect("registered");
        assert!(
            shown
                .iter()
                .any(|(w, _)| w.contains("a file nobody writes")),
            "a group-less wait is kept: {shown:?}"
        );
        settled("test-sweep-groupless");
    }

    /// #330: `any_dead` is the cheap pre-check the renderer runs — false when every group lives, so
    /// an idle frame does not pay for a sweep it does not need.
    ///
    /// `process_group(0)` as in the sweep test: without it the child shares the harness's group, and
    /// `kill(-pid, 0)` on a non-leader pid answers ESRCH, so every wait would read as already dead.
    #[cfg(unix)]
    #[test]
    fn any_dead_is_false_when_every_held_group_is_running() {
        let _serial = serial();
        use std::os::unix::process::CommandExt;
        use std::process::{Command, Stdio};
        let mut live = Command::new("bash")
            .arg("-c")
            .arg("sleep 30")
            .process_group(0)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start the live group");
        armed(
            "agent",
            "test-anydead-live",
            "still going".to_string(),
            Some(live.id()),
        );
        // The store is process-global, so a sibling test can leave an already-dead entry behind and
        // `any_dead` would answer for that instead of for this one. Sweep first, so what remains is
        // this test's own live group.
        let _ = sweep();
        assert!(!any_dead(), "nothing has ended");
        settled("test-anydead-live");
        let _ = live.kill();
        let _ = live.wait();
    }
}
