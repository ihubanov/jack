//! #160 parity — the inspection subcommands read the SAME plugin roots a session loads.
//!
//! `jack agents` / `jack skills` / `jack commands` / `jack hooks` (and `--dump-agents`) once read
//! only the explicit `--plugin-dir`, which is empty unless the caller passes it. An INSTALLED
//! plugin — resolved from the config store's `installed.json`, no flag at all — was therefore
//! invisible: `jack hooks` printed `0 (none)` and `jack agents` showed only the built-ins, while the
//! session itself loaded that plugin's hooks and agents. This is the exact disagreement the
//! `--dump-*` surfaces had already fixed (#160), left behind on the subcommand side.
//!
//! These tests drive the shipped binary against a fabricated plugin INSTALLED (enabled) into a
//! scratch config store and require every inspection surface to list it with NO `--plugin-dir`.
//!
//! Listing is driven through the binary, not the library, because the defect was in the binary's
//! own call sites in `main.rs`; a library-only test could not see the wrong roots being passed.

use std::path::{Path, PathBuf};
use std::process::Command;

// The manifest directory name comes from the crate's own constant rather than the vendor literal.
// jack-cli is bin-only, so a test cannot reach `plugin_ident` by crate path; `#[path]` is how
// `plugins_301.rs` and `plugin_roots_736.rs` reach it too. This file reads only `MANIFEST_DIR`, so
// the module's other consts are dead code here.
#[allow(dead_code)]
#[path = "../src/plugin_ident.rs"]
mod plugin_ident;

/// A scratch tree: `cfg/` (config home), `home/`, and `cwd/`. The fabricated plugin is INSTALLED
/// into the config store (`cfg/plugins/<install_path>`), reached by the session with no flag.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-inspect-roots-{}-{}-{}",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        for dir in ["cfg", "home", "cwd"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        Self { root }
    }

    fn cfg(&self) -> PathBuf {
        self.root.join("cfg")
    }

    /// The installed payload root the pin resolves to: `<cfg>/plugins/<install_path>`.
    fn installed_root(&self) -> PathBuf {
        self.cfg().join("plugins").join("probe-1.0.0")
    }

    fn write(&self, under: &Path, rel: &str, body: &str) {
        let path = under.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    /// Fabricate one plugin with an agent, a skill, a command and a hook, and INSTALL it enabled.
    fn with_installed_plugin(&self) -> &Self {
        let root = self.installed_root();
        std::fs::create_dir_all(&root).unwrap();
        self.write(
            &root,
            &format!("{}/plugin.json", plugin_ident::MANIFEST_DIR),
            r#"{"name":"probe","version":"1.0.0"}"#,
        );
        self.write(
            &root,
            "agents/genie.md",
            "---\nname: genie\ndescription: fabricated plugin agent\n---\nYou are the genie.\n",
        );
        self.write(
            &root,
            "skills/rig/SKILL.md",
            "---\nname: rig\ndescription: fabricated plugin skill\n---\nrig body\n",
        );
        self.write(
            &root,
            "commands/deploy.md",
            "---\nname: deploy\ndescription: fabricated plugin command\n---\ndeploy body\n",
        );
        self.write(
            &root,
            "hooks/hooks.json",
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"echo pre"}]}]}}"#,
        );
        self.write(
            &self.cfg().join("plugins"),
            "installed.json",
            r#"{"schema":1,"plugins":{"probe@local":{"name":"probe","source":"local","version":"1.0.0","digest":"sha256:deadbeef","install_path":"probe-1.0.0","installed_at":"","enabled":true}}}"#,
        );
        self
    }

    fn jack(&self, args: &[&str]) -> (Option<i32>, String, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_jack"))
            .args(args)
            .current_dir(self.root.join("cwd"))
            .env("JACK_CONFIG_DIR", self.cfg())
            // An empty HOME keeps the machine's installed Squire out of every roster assertion.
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

fn named_item_count(doc: &serde_json::Value, name: &str) -> usize {
    doc["items"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|row| row["name"].as_str() == Some(name))
                .count()
        })
        .unwrap_or(0)
}

/// The whole defect in one test: an installed plugin's agent/skill/command/hook all appear with NO
/// `--plugin-dir`, on the listing surface AND the dump surface, matching what the session loads.
#[test]
fn installed_plugin_payloads_appear_without_a_plugin_dir_flag() {
    let s = Scratch::new("all");
    s.with_installed_plugin();

    // `jack agents` — the roster must carry the plugin's agent, not only the built-ins.
    let (code, roster, err) = s.jack(&["agents"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    assert!(
        roster.contains("probe:genie"),
        "`jack agents` hid the installed plugin's agent: {roster}"
    );

    // `jack skills` — the plugin's skill.
    let (code, skills, err) = s.jack(&["skills", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let skills: serde_json::Value = serde_json::from_str(&skills).expect("skills JSON");
    assert!(
        named_item_count(&skills, "probe:rig") > 0,
        "`jack skills` hid the installed plugin's skill: {skills}"
    );

    // `jack commands` — the plugin's command.
    let (code, commands, err) = s.jack(&["commands", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let commands: serde_json::Value = serde_json::from_str(&commands).expect("commands JSON");
    // Commands render with a leading slash (`/probe:deploy`), unlike agents/skills.
    assert!(
        named_item_count(&commands, "/probe:deploy") > 0,
        "`jack commands` hid the installed plugin's command: {commands}"
    );

    // `jack hooks` — the plugin's hook. This is the surface that printed `0 (none)` in the bug.
    let (code, hooks, err) = s.jack(&["hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(
        hooks["total"], 1,
        "`jack hooks` reported 0 instead of the installed plugin's hook: {hooks}"
    );
    let plugin_hook_rows = hooks["items"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|row| row["source"] == "plugin:probe")
                .count()
        })
        .unwrap_or(0);
    assert_eq!(
        plugin_hook_rows, 1,
        "exactly one plugin hook row must be listed: {hooks}"
    );

    // `--dump-agents` — the dump surface must agree with the session too.
    let (code, dumped, err) = s.jack(&["--dump-agents", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let dumped: serde_json::Value = serde_json::from_str(&dumped).expect("dump JSON");
    let listed = dumped
        .as_array()
        .map(|defs| {
            defs.iter()
                .filter(|def| def["agent_type"] == "probe:genie")
                .count()
        })
        .unwrap_or(0);
    assert_eq!(
        listed, 1,
        "`--dump-agents` hid the installed plugin's agent: {dumped}"
    );
}

/// #122/#912: an explicit `--plugin-dir` that is ALSO the installed root is one plugin, listed
/// once — never doubled.
#[test]
fn an_explicit_root_that_is_also_installed_is_listed_once() {
    let s = Scratch::new("dedupe");
    s.with_installed_plugin();
    let dir = s.installed_root().to_string_lossy().into_owned();

    let (code, dumped, err) = s.jack(&["--dump-agents", "--json", "--plugin-dir", &dir]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let dumped: serde_json::Value = serde_json::from_str(&dumped).expect("dump JSON");
    let listed = dumped
        .as_array()
        .map(|defs| {
            defs.iter()
                .filter(|def| def["agent_type"] == "probe:genie")
                .count()
        })
        .unwrap_or(0);
    assert_eq!(
        listed, 1,
        "the same plugin reached as flag and installed root must appear once: {dumped}"
    );

    let (code, hooks, err) = s.jack(&["--plugin-dir", &dir, "hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(
        hooks["total"], 1,
        "a doubled root must not fire/list the hook twice: {hooks}"
    );
}
