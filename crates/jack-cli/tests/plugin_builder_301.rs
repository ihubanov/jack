//! #301 (PR3) — the `plugin-builder` agent is registered and its door is offered.
//!
//! The scripted end-to-end half lives in `plugin_builder_301_e2e.rs`: it needs `live-transport`,
//! while everything here runs in a default build.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A scratch directory removed on drop, so a failing assertion does not leak a tree.
struct Scratch {
    path: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path =
            std::env::temp_dir().join(format!("jack-301-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Run `jack` with a scratch config home; `cwd` is the scratch root, never the checkout.
fn jack(home: &Path, args: &[String]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    cmd.env("HOME", home);
    cmd.current_dir(home);
    cmd.output().expect("run jack")
}

/// The same, but run FROM the checkout — `--dump-self-map` scans `crates/` off the current directory,
/// so from a scratch cwd it fails with "cannot read …/crates". Trust is pre-recorded for that tree
/// because a dump in an untrusted workspace is refused.
fn jack_in_checkout(home: &Path, args: &[String]) -> Output {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the checkout root resolves");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    cmd.env("HOME", home);
    cmd.current_dir(&root);
    cmd.output().expect("run jack")
}

/// One `--dump-agents --json` row by type, or `None`.
fn dumped_agent(home: &Path, name: &str) -> Option<serde_json::Value> {
    let out = jack(home, &["--dump-agents".to_string(), "--json".to_string()]);
    assert!(
        out.status.success(),
        "the dump must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("dump-agents is JSON");
    parsed
        .as_array()
        .expect("the dump is an array")
        .iter()
        .find(|row| row["agent_type"] == name)
        .cloned()
}

/// The type is in the shipped roster under its own prompt — the fact everything else rests on.
///
/// `own_prompt` is the discriminating field: an unregistered name still appears in a dump, resolved
/// down to `general-purpose`, so asserting only on presence would pass on the fallback. The fence
/// (it must WRITE, unlike the guides beside it) is asserted in `jack-core`'s own test, where
/// `is_read_only_subagent` is reachable.
#[test]
fn the_plugin_builder_is_a_registered_agent_with_its_own_prompt() {
    let home = Scratch::new("registered");
    let row = dumped_agent(&home.path, "plugin-builder")
        .expect("plugin-builder must be in the dumped roster");
    assert_eq!(
        row["own_prompt"], true,
        "plugin-builder must carry its own prompt, not fall back: {row}"
    );
    let prompt = row["system"].as_str().unwrap_or_default();
    assert!(
        prompt.contains("You are a plugin builder"),
        "the dumped prompt must be the builder's own: {prompt}"
    );
    let when = row["when_to_use"].as_str().unwrap_or_default();
    assert!(
        when.contains("plugin"),
        "the when-to-use line must carry the vocabulary a user's ask shares: {when}"
    );
}

/// `/plugin-builder` is in the command registry, so it is offered in the menu and `/help`.
///
/// The registry lives in `jack_tui`, whose only visible-to-binary form is the generated self-map
/// (`--dump-commands` lists *plugin* commands, a different surface). This reads the map the binary
/// embeds, so it is the same bytes the `/help` reply is built from.
#[test]
fn the_plugin_builder_is_offered_as_a_slash_command() {
    let home = Scratch::new("menu");
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the checkout root resolves");
    let trust = Command::new(env!("CARGO_BIN_EXE_jack"))
        .arg("--trust-workspace")
        .env("JACK_CONFIG_DIR", &home.path)
        .env("HOME", &home.path)
        .current_dir(&root)
        .status()
        .expect("trust step");
    assert!(trust.success(), "recording trust must succeed");
    let out = jack_in_checkout(&home.path, &["--dump-self-map".to_string()]);
    assert!(
        out.status.success(),
        "the dump must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let map: serde_json::Value = serde_json::from_slice(&out.stdout).expect("the self-map is JSON");
    let builtins = map["static"]["commands"]["interactive_builtins"]
        .as_array()
        .expect("the map carries the builtin table");
    assert!(
        builtins.iter().any(|name| name == "plugin-builder"),
        "the registry must carry the door: {builtins:?}"
    );
}
