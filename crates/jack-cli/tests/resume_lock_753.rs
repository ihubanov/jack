//! Held-session refusal acceptance (#753).
//!
//! The property the issue states: a second process opening a session that is already open must
//! be REFUSED, and the refusal must be actionable — it names who holds the session and offers
//! the way out. This drives the shipped binary, so it proves the behaviour of the artifacts a
//! user actually runs rather than the store's own unit surface.
//!
//! The lock is taken in-process by the test (`SessionStore::create` keeps its guard alive for as
//! long as the value lives), which is the same kernel state a second process produces — the
//! `flock` is per open file description, so the holder's identity in the message is this test
//! process. That is what makes the "names the pid" half checkable without a second `jack`.
//!
//! Feature-gated with `live-transport`, the same way `held_session.rs` is: a build without it
//! refuses `--print` at the transport gate BEFORE any session is opened, so the open sites this
//! file exercises are not even reached. Running it ungated would report "refused, but for the
//! wrong reason" — the failure this gate prevents.
#![cfg(feature = "live-transport")]

use std::path::{Path, PathBuf};
use std::process::Command;

use jack_core::session::SessionStore;

/// Scratch root removed on drop — on the panic path too, so a failing test leaves nothing behind
/// (#644: nothing of ours accumulates on the root disk).
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "jack-753-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("scratch root");
        Self(dir)
    }

    fn config_home(&self) -> PathBuf {
        self.0.join("config")
    }

    fn workspace(&self) -> PathBuf {
        self.0.join("work")
    }
}

/// Opt the scratch workspace into trust the way a user does, so no test-only bypass is involved.
fn trust_workspace(scratch: &Scratch) {
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", scratch.config_home())
        .env("HOME", scratch.config_home())
        .current_dir(scratch.workspace())
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");
}

/// The session is held by THIS process, and its recorded title is what a refusal must prefer
/// over the uuid — that is the half of the message a human recognises.
fn hold_a_titled_session(scratch: &Scratch, id: &str, title: &str) -> jack_core::session::Session {
    let store = SessionStore::new(scratch.config_home(), scratch.workspace());
    let mut session = store.create(id).expect("create the held session");
    session.record_custom_title(title).expect("record title");
    session
}

fn stderr_of_resume(scratch: &Scratch, id: &str) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(["--resume", id, "--print", "carry on"])
        .env("JACK_CONFIG_DIR", scratch.config_home())
        .env("HOME", scratch.config_home())
        // Never reached: the lock is claimed before the first model call. Named so a regression
        // that moved the open AFTER the call would fail loudly instead of dialling out.
        .env("JACK_BASE_URL", "http://127.0.0.1:9")
        .env("JACK_MODEL", "nvidia/DeepSeek-V4.1-Flash-NVFP4")
        .current_dir(scratch.workspace())
        .output()
        .expect("spawn jack --resume");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// Wait, bounded, for `id` to read as free once its holder is gone (#784).
///
/// Closing the lock fd releases the `flock` inside that same `close(2)`, so the release is atomic
/// against this process — but not against children. `fork` dups every descriptor, so a child that
/// was spawned while the lock was open (every `jack` here is one) keeps the open file description
/// alive between `fork` and `exec`, and the session briefly still reads as held. Asserting FREE
/// synchronously races those spawns; on a loaded CI runner that is a real flake. The deadline means
/// a genuinely leaked lock still fails instead of being papered over.
fn wait_free(store: &SessionStore, id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while store.holder_of(id).is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "{id} never read as free after its holder was dropped"
        );
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// #753: a session open in another process is refused, and the refusal is actionable.
#[test]
fn a_held_session_is_refused_by_name_and_pid() {
    let scratch = Scratch::new("refused");
    std::fs::create_dir_all(scratch.workspace()).expect("workspace");
    trust_workspace(&scratch);

    const ID: &str = "75375375-3753-4753-8753-753753753753";
    let _held = hold_a_titled_session(&scratch, ID, "pptp-fix");

    let (ok, stderr) = stderr_of_resume(&scratch, ID);
    assert!(!ok, "resuming a held session must FAIL, got:\n{stderr}");
    assert!(
        stderr.contains("pptp-fix"),
        "the refusal must name the session by its recorded title, not a uuid:\n{stderr}"
    );
    assert!(
        stderr.contains(&std::process::id().to_string()),
        "the refusal must name the HOLDING pid — 'in use' alone leaves nothing to act on:\n{stderr}"
    );
    assert!(
        stderr.contains("fork"),
        "the refusal must offer the way out (fork into a copy):\n{stderr}"
    );
    // The generic open failure would hide all of the above, so its text must NOT be what shipped.
    assert!(
        !stderr.contains("error: session:"),
        "a held session must not report as a generic I/O failure:\n{stderr}"
    );
}

/// The other half of the same contract: once the holder is gone, the same resume succeeds. Without
/// this, a refusal that never releases would read as correct and strand the session forever.
#[test]
fn the_same_resume_succeeds_once_the_holder_is_released() {
    let scratch = Scratch::new("released");
    std::fs::create_dir_all(scratch.workspace()).expect("workspace");
    trust_workspace(&scratch);

    const ID: &str = "75375376-3753-4753-8753-753753753754";
    let held = hold_a_titled_session(&scratch, ID, "pptp-fix");
    let (refused, _) = stderr_of_resume(&scratch, ID);
    assert!(!refused, "precondition: the held session is refused");

    drop(held);

    // Re-open from the test to prove the kernel released the lock, then hand the session to the
    // child — which must now get past the lock. Its turn may still fail without a provider, so the
    // assertion is on the ABSENCE of the refusal, not on success.
    let store = SessionStore::new(scratch.config_home(), scratch.workspace());
    wait_free(&store, ID);
    let reopened = store.resume(ID).expect("the released session re-opens");
    drop(reopened);
    wait_free(&store, ID);

    let (_, stderr) = stderr_of_resume(&scratch, ID);
    assert!(
        !stderr.contains("attach to that window"),
        "a released session must not be refused:\n{stderr}"
    );
}

/// A file that merely LOOKS held — a lock file left behind by a dead process — is not a holder.
/// This is the case a pid registry would get wrong, and the reason the check asks the lock.
#[test]
fn a_stale_lock_file_does_not_refuse_a_resume() {
    let scratch = Scratch::new("stale");
    std::fs::create_dir_all(scratch.workspace()).expect("workspace");
    trust_workspace(&scratch);

    const ID: &str = "75375377-3753-4753-8753-753753753755";
    {
        let store = SessionStore::new(scratch.config_home(), scratch.workspace());
        let mut session = store.create(ID).expect("create");
        session.record_custom_title("stale-one").expect("title");
    } // lock released here

    // A lock file naming a pid that no longer holds the lock: exactly what a crash leaves.
    let store = SessionStore::new(scratch.config_home(), scratch.workspace());
    // Wait for the block above to actually release before planting, so the write cannot be raced
    // by the release it is meant to survive (#784). `holder_of` asks the lock, not the pid in the
    // record, so nothing below depends on the planted pid being meaningful.
    wait_free(&store, ID);
    let lock_path: &Path = &store.lock_path(ID);
    std::fs::write(lock_path, r#"{"pid":1,"since":0}"#).expect("plant a stale lock file");
    wait_free(&store, ID);

    let (_, stderr) = stderr_of_resume(&scratch, ID);
    assert!(
        !stderr.contains("attach to that window"),
        "a dead holder must not refuse a resume:\n{stderr}"
    );
}
