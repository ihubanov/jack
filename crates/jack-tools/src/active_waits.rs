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

/// One held wait: what kind, its id, its label, and when it began.
#[derive(Clone, Debug)]
struct Wait {
    kind: &'static str,
    id: String,
    what: String,
    since: u64,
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

/// A wait has begun. `kind` is the row's prefix (`watch`, `monitor`, `agent`); `id` keys it so the
/// matching [`settled`] removes exactly this one.
pub fn armed(kind: &'static str, id: &str, what: String) {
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

    /// The store is process-global, so each test uses its own id and reads the shared set.
    #[test]
    fn an_armed_wait_shows_with_its_kind_and_disappears_when_settled() {
        armed("watch", "test-arm", "CI jobs for the MR".to_string());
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
        session_registered();
        assert!(
            snapshot().is_some(),
            "a registered session PASSes on an empty row instead of SKIPping"
        );
    }

    #[test]
    fn arming_twice_on_one_id_lists_it_once() {
        armed("monitor", "test-dup", "the deploy log".to_string());
        armed("monitor", "test-dup", "the deploy log".to_string());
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
}
