//! #756 — the data-egress rule: per-project policy for `SendMessage` to a peer whose traffic
//! LEAVES this machine.
//!
//! Every case drives the SHIPPED BINARY (`CARGO_BIN_EXE_jack`) through `--dump-egress`, which
//! resolves the decision from the same settings layers and the same classifier a live turn uses.
//! That surface is part of the default build deliberately: `mod peer` (the launch wiring) is
//! `live-transport`-gated, so a decision reachable only from there would compile to nothing in a
//! bare `cargo test` and a green run would prove nothing.
//!
//! The three cases the brief names:
//!
//! * **warn** — the default; the send proceeds and the model is told the bytes left the machine;
//! * **deny** — the send is refused with a reason, and nothing is written to the socket;
//! * **cleared peer** — a Jack-to-Jack send passes through even under `deny`.
//!
//! Hermetic by construction: `HOME` points at a scratch dir where no runtime registry is installed,
//! so no AMBIENT official location resolves; the uncleared location is the one this test declares
//! through `JACK_PEER_SOCKET_DIRS`. Nothing here depends on whether the developer running the suite
//! happens to have a runtime installed.

use std::path::PathBuf;
use std::process::Command;

/// A scratch tree: `cfg/`, `home/`, `cwd/`, and a foreign sockets dir.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("jack-756-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["cfg", "home", "cwd", "foreign"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Self { root }
    }

    /// Write a project settings file under `.jack/settings.json` in the cwd.
    fn project_settings(&self, body: &str) -> &Self {
        let dir = self.root.join("cwd").join(".jack");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("settings.json"), body).unwrap();
        self
    }

    /// Write the user settings layer.
    fn user_settings(&self, body: &str) -> &Self {
        std::fs::write(self.root.join("cfg").join("settings.json"), body).unwrap();
        self
    }

    /// The `uds:` address of a peer in the declared official (traffic-leaves-the-machine) location.
    fn uncleared(&self) -> String {
        format!("uds:{}/42.sock", self.root.join("foreign").display())
    }

    /// The `uds:` address of a local Jack session in a directory no location covers.
    fn jack_socket(&self) -> String {
        format!("uds:{}/777.sock", self.root.join("jack-local").display())
    }

    /// Run the shipped binary with a controlled `HOME`/`JACK_CONFIG_DIR` and one declared
    /// `official` socket location. `JACK_PEER_SOCKET_DIRS` is the configured-extras seam (#749),
    /// so the test states which directory is the cloud target instead of finding one.
    fn jack(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_jack"))
            .args(args)
            .current_dir(self.root.join("cwd"))
            // The env NAMES come from the shipping constants, not from literals retyped here:
            // the self-map gate (`ops/self-map-regen.sh --check`) inventories every `JACK_*`
            // literal together with the file that carries it, so a new literal in a new test
            // file is a drift the conformance job reds on. Reading the constants keeps this file
            // out of that inventory and keeps the name in ONE place.
            .env(jack_config::CONFIG_DIR_KEYS[0], self.root.join("cfg"))
            .env("HOME", self.root.join("home"))
            // One declared official location: `<dir>:official`.
            .env(
                jack_peer::PEER_SOCKET_DIRS_KEYS[0],
                format!("{}:official", self.root.join("foreign").display()),
            )
            .output()
            .expect("run jack");
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn the_default_policy_warns_and_does_not_refuse() {
    // No `peerEgress` anywhere: the operator's item 4 default — a cloud runtime target WARNS.
    let scratch = Scratch::new("default");
    let uncleared = scratch.uncleared();
    let (code, stdout, stderr) = scratch.jack(&["--dump-egress", &uncleared]);

    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("warn"),
        "the default decision must be warn, got:\n{stdout}"
    );
    assert!(
        stdout.contains("uncleared"),
        "the target must classify as uncleared, got:\n{stdout}"
    );
    assert!(
        stdout.contains("LEAVES this machine"),
        "the warning must say what happens to the bytes, got:\n{stdout}"
    );
    // NOT `!stdout.contains("deny")`: the warn text itself suggests setting `peerEgress` to `deny`,
    // so that word appears in a correct warn. Assert on the refusal sentence instead.
    assert!(
        !stdout.contains("refused"),
        "the default must not refuse, got:\n{stdout}"
    );
}

#[test]
fn a_project_denies_the_uncleared_send_with_a_reason() {
    let scratch = Scratch::new("deny");
    scratch.project_settings(r#"{"peerEgress":"deny"}"#);
    let uncleared = scratch.uncleared();
    let (code, stdout, stderr) = scratch.jack(&["--dump-egress", &uncleared]);

    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("deny"),
        "a project `deny` must refuse, got:\n{stdout}"
    );
    // The reason has to be actionable: what happened, and how to change it.
    assert!(
        stdout.contains("Nothing was sent"),
        "the refusal must say nothing was sent, got:\n{stdout}"
    );
    assert!(
        stdout.contains("peerEgress"),
        "the refusal must name the key that changes it, got:\n{stdout}"
    );
}

#[test]
fn a_cleared_peer_passes_through_even_under_deny() {
    let scratch = Scratch::new("cleared");
    scratch.project_settings(r#"{"peerEgress":"deny"}"#);
    let local = scratch.jack_socket();
    let (code, stdout, stderr) = scratch.jack(&["--dump-egress", &local]);

    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("cleared"),
        "a Jack session must classify as cleared, got:\n{stdout}"
    );
    assert!(
        stdout.contains("allow"),
        "a cleared peer must be allowed even under deny, got:\n{stdout}"
    );
    assert!(
        !stdout.contains("Nothing was sent"),
        "no refusal may be produced for a local peer, got:\n{stdout}"
    );
}

#[test]
fn the_user_layer_policy_applies_when_the_project_says_nothing() {
    // `deny` set per-machine rather than per-project: the layers compose, so a project with no
    // opinion inherits the operator's.
    let scratch = Scratch::new("user-layer");
    scratch.user_settings(r#"{"peerEgress":"deny"}"#);
    let uncleared = scratch.uncleared();
    let (code, stdout, stderr) = scratch.jack(&["--dump-egress", &uncleared]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("deny"),
        "the user layer must govern a project that says nothing, got:\n{stdout}"
    );
}

#[test]
fn json_reports_the_class_policy_and_decision() {
    let scratch = Scratch::new("json");
    scratch.project_settings(r#"{"peerEgress":"deny"}"#);
    let uncleared = scratch.uncleared();
    let (code, stdout, stderr) = scratch.jack(&["--dump-egress", &uncleared, "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");

    let value: serde_json::Value = serde_json::from_str(stdout.trim())
        .unwrap_or_else(|err| panic!("expected a JSON array, got {err}:\n{stdout}"));
    let row = &value.as_array().expect("array")[0];
    assert_eq!(row["class"], "uncleared");
    assert_eq!(row["policy"], "deny");
    assert_eq!(row["decision"], "deny");
    assert_eq!(row["address"], serde_json::json!(uncleared));
}

#[test]
fn no_address_is_the_documented_missing_argument_diagnostic() {
    // `--dump-egress` takes `num_args = 1..`, so clap rejects the flag BEFORE `dump_egress` runs:
    // the observable is `report()`'s missing-argument diagnostic and exit 1, not the exit 2 the
    // handler returns for a harness error. Asserting 2 was wrong and the pipeline said so
    // (12716). What the test still pins is the thing that matters — a caller that asked for a
    // decision and got none must not read exit 0 as "allowed".
    let scratch = Scratch::new("usage");
    let (code, _stdout, stderr) = scratch.jack(&["--dump-egress"]);
    assert_eq!(code, Some(1), "stderr: {stderr}");
    assert_eq!(
        stderr, "error: option '--dump-egress <address>...' argument missing\n",
        "the diagnostic is the one every other missing-argument option prints"
    );
}
