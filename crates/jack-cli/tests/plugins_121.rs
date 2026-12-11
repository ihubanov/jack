//! #121: `jack hooks` and `--dump-hooks` must LIST the same plugin hooks the session path FIRES.
//!
//! `plugin_hooks()` unwrapped the `hooks/hooks.json` wrapper to its inner event object; `assets.rs`
//! then did a second `get("hooks")` on that already-unwrapped value, got `None` every time, and
//! skipped every plugin hook. So `jack hooks` reported `total: 0` for a root that fires perfectly
//! well — the listing denied what the session ran.
//!
//! The fix is one shared loader ([`jack_core::hooks::plugin_hooks_object`]) used by the FIRING path
//! (`session_hooks`) and the LISTING path alike, so the two cannot desync again. These tests hold
//! both surfaces against ONE plugin root and require the same events and the same count from each.
//!
//! Listing is driven through the shipped binary, not the library, because the defect was in the
//! binary's own call site (`assets.rs`) — a library-only test would have missed it.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A scratch tree: `cfg/` (config home), `home/`, `cwd/`, and a `plugin/` root outside them.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-p121-{}-{}-{}",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        for dir in ["cfg", "home", "cwd", "plugin"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Self { root }
    }

    fn plugin(&self) -> PathBuf {
        self.root.join("plugin")
    }

    fn write_plugin(&self, rel: &str, body: &str) {
        let path = self.plugin().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// A plugin root whose manifest says `probe` and which declares `n` distinct hook events.
    fn with_hooks(&self, n: usize) -> &Self {
        self.write_plugin(
            ".claude-plugin/plugin.json",
            r#"{"name":"probe","version":"1.0.0"}"#,
        );
        let events: Vec<String> = ["PreToolUse", "PostToolUse", "SessionStart", "Stop"]
            .iter()
            .take(n)
            .map(|event| {
                format!(
                    r#""{event}":[{{"hooks":[{{"type":"command","command":"echo {event}"}}]}}]"#
                )
            })
            .collect();
        self.write_plugin(
            "hooks/hooks.json",
            &format!("{{\"hooks\":{{{}}}}}", events.join(",")),
        );
        self
    }

    fn jack(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_jack"))
            .args(args)
            .current_dir(self.root.join("cwd"))
            .env("JACK_CONFIG_DIR", self.root.join("cfg"))
            .env("HOME", self.root.join("home"))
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

fn count(items: &serde_json::Value) -> u64 {
    if let Some(array) = items.as_array() {
        return array.len() as u64;
    }
    items.as_object().map_or(0, |object| object.len() as u64)
}

/// The whole defect in one test: N plugin hooks are listed by BOTH surfaces, with the same count.
#[test]
fn listing_a_plugin_root_reports_the_hooks_the_session_would_fire() {
    let s = Scratch::new("agree");
    s.with_hooks(3);
    let root = s.plugin();
    let dir = root.to_string_lossy().into_owned();

    // The FIRING side's own view — this one was never broken, and is the reference.
    let (code, spoken, err) = s.jack(&["--dump-hooks", "--json", "--plugin-dir", &dir]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let fired: serde_json::Value = serde_json::from_str(&spoken).expect("dump JSON");
    assert_eq!(
        count(&fired["plugins"]["probe"]),
        3,
        "--dump-hooks must keep seeing every plugin hook: {spoken}"
    );

    // The LISTING side must agree, event for event. `--plugin-dir` is a GLOBAL flag, so it comes
    // BEFORE the subcommand — `hooks` reads the resolved roots, it does not take its own.
    let (code, listed, err) = s.jack(&["--plugin-dir", &dir, "hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let listed: serde_json::Value = serde_json::from_str(&listed).expect("hooks JSON");
    assert_eq!(
        listed["total"], 3,
        "`jack hooks` reported {} instead of 3 — the listing denied what fires: {listed}",
        listed["total"]
    );
    assert_eq!(
        count(&listed["items"]),
        3,
        "listed items must match the count: {listed}"
    );
    for event in ["PreToolUse", "PostToolUse", "SessionStart"] {
        // Each row renders as `<event> [<matcher>] <command>` in `name`.
        assert!(
            listed["items"].as_array().unwrap().iter().any(|row| {
                row["name"]
                    .as_str()
                    .is_some_and(|name| name.starts_with(event))
                    && row["source"] == "plugin:probe"
            }),
            "{event} is fired but missing from the listing: {listed}"
        );
    }
}

/// Both surfaces call the SAME loader, so the counts agree at a second size too — a fix that
/// special-cased one number would pass at exactly one.
#[test]
fn counts_agree_at_two_different_plugin_sizes() {
    for n in [1usize, 4] {
        let s = Scratch::new(&format!("size{n}"));
        s.with_hooks(n);
        let dir = s.plugin().to_string_lossy().into_owned();
        let (_, spoken, err) = s.jack(&["--dump-hooks", "--json", "--plugin-dir", &dir]);
        assert_eq!(err, "", "n={n}");
        let (_, listed, _) = s.jack(&["--plugin-dir", &dir, "hooks", "--json"]);
        let fired: serde_json::Value = serde_json::from_str(&spoken).expect("dump JSON");
        let listed: serde_json::Value = serde_json::from_str(&listed).expect("hooks JSON");
        assert_eq!(
            count(&fired["plugins"]["probe"]),
            listed["total"],
            "n={n}: listing and firing disagree — fired {}, listed {}",
            count(&fired["plugins"]["probe"]),
            listed["total"]
        );
    }
}

/// A root with no readable manifest is not a plugin, and a root with no `hooks.json` declares no
/// hooks — the listing reports an empty set rather than inventing rows or failing.
#[test]
fn a_root_without_hooks_lists_nothing_and_still_succeeds() {
    let s = Scratch::new("bare");
    s.write_plugin(
        ".claude-plugin/plugin.json",
        r#"{"name":"probe","version":"1.0.0"}"#,
    );
    let dir = s.plugin().to_string_lossy().into_owned();
    let (code, listed, err) = s.jack(&["--plugin-dir", &dir, "hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let listed: serde_json::Value = serde_json::from_str(&listed).expect("hooks JSON");
    assert_eq!(listed["total"], 0);
}

/// The loader itself: the inner object is what comes back, so a caller never unwraps twice.
#[test]
fn the_shared_loader_returns_the_inner_event_object() {
    let s = Scratch::new("loader");
    s.with_hooks(2);
    let root: &Path = &s.plugin();
    let value = jack_core::hooks::plugin_hooks_object(root)
        .expect("a readable hooks.json yields its inner object");
    assert!(value.get("hooks").is_none(), "the wrapper is already gone");
    assert!(value.get("PreToolUse").is_some());
    assert!(jack_core::hooks::plugin_hooks_object(&s.root.join("absent")).is_none());
}
