//! Startup-ordering and first-run-message gate for the interactive launch (issue #128).
//!
//! The defect: `run_interactive` initialised the TUI *first* and resolved the provider *second*,
//! so a session that could never run painted a full interactive frame and then died over the
//! provider error with the text mangled into the footer — and the text named a vendor variable
//! the user never set.
//!
//! These tests observe the **shipped binary**, not a unit mock: a provider that cannot resolve
//! must fail BEFORE the TUI takes the screen. "Took the screen" is observed as the alternate-screen
//! escape sequence in captured stdout, so the property is measured, not inferred (plan §6.4.1).
//!
//! Feature-gated on `tui`: without it the binary has no interactive path at all, and the
//! assertions here would pass vacuously. Run with `cargo test -p jack-cli --features tui`.

#![cfg(feature = "tui")]

use std::process::{Command, Stdio};

/// The alternate-screen entry sequence (`ESC [ ? 1049 h`) — the marker that the TUI has taken
/// over the terminal.
const ALT_SCREEN: &str = "\u{1b}[?1049h";

/// The exact first-run diagnostic (issue #128): names Jack's own variable and shows the expected
/// form; it does NOT advertise a vendor variable as the thing to set.
const EXPECTED_MSG: &str = concat!(
    "error: no model gateway is configured for this session\n",
    "\n",
    "Set JACK_BASE_URL to the base URL of the local gateway serving the Messages API, ",
    "for example:\n",
    "\n",
    "    JACK_BASE_URL=http://127.0.0.1:8100\n"
);

/// Run `jack` with no prompt (the interactive path) and a controlled environment, stdin closed.
fn jack_interactive(envs: &[(&str, &str)], unset: &[&str]) -> (Option<i32>, Vec<u8>, String) {
    // #188: the interactive launch is a live session, and a fresh config home holds no trust
    // record — so the trust gate would refuse BEFORE the provider-resolution failure this test is
    // about. Opt in exactly as a user does: a scratch config home, and record this cwd in it. The
    // check is passed legitimately; no env var or cfg bypasses it.
    // A scratch config home UNIQUE PER CALL, not per process: the tests in this binary run as
    // parallel threads of ONE process, so a process-keyed path is SHARED and the two tests race
    // on the trust record — one records trust while the other runs `jack` before the write lands,
    // and the refusal masks the provider message under test.
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let scratch = std::env::temp_dir().join(format!(
        "jack-interactive-startup-{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&scratch).expect("scratch config home");
    let cwd = std::env::current_dir().expect("cwd");
    let status = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &scratch)
        .env("HOME", &scratch)
        .current_dir(&cwd)
        .status()
        .expect("run jack --trust-workspace");
    assert!(status.success(), "recording trust must succeed");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    // A deterministic environment: never inherit a gateway variable from the test runner.
    cmd.env("JACK_CONFIG_DIR", &scratch)
        .env("HOME", &scratch)
        .env_remove("JACK_BASE_URL")
        .env_remove("ANTHROPIC_BASE_URL")
        .stdin(Stdio::null());
    for k in unset {
        cmd.env_remove(k);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("run jack");
    (
        out.status.code(),
        out.stdout,
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

/// GATE: no terminal init when provider resolution fails.
///
/// Fail-first evidence (un-fixed tree): the frame was painted, so stdout carried 1000+ bytes of
/// escape sequences. Negative control (the two steps swapped back to today's order): the
/// alternate-screen sequence appears, so this assertion fails.
#[test]
fn no_terminal_init_when_provider_cannot_be_resolved() {
    let (code, stdout, stderr) = jack_interactive(&[], &[]);
    assert_eq!(code, Some(1), "exit code");

    // The screen was never taken: neither the generic escape traffic of a painted frame…
    assert!(
        !stdout.contains(&0x1b),
        "stdout must carry no terminal control output when startup fails: {:?}",
        String::from_utf8_lossy(&stdout)
    );
    // …nor, specifically, the alternate-screen switch the TUI issues when it takes the screen.
    assert!(
        !stdout
            .windows(ALT_SCREEN.len())
            .any(|w| w == ALT_SCREEN.as_bytes()),
        "the alternate-screen escape must not be emitted when the provider cannot resolve"
    );

    // The failure is reported on the ordinary screen, in Jack's own words.
    assert!(stderr.contains("JACK_BASE_URL"), "stderr: {stderr:?}");
}

/// GATE: the message text is pinned, and it does not present a vendor variable as the fix.
#[test]
fn provider_failure_message_names_jack_base_url() {
    let (_, _, stderr) = jack_interactive(&[], &[]);
    assert_eq!(stderr, EXPECTED_MSG, "the pinned first-run message");
    assert!(
        !stderr.contains("ANTHROPIC_BASE_URL"),
        "the message must not name the vendor variable the user never set: {stderr:?}"
    );
}
