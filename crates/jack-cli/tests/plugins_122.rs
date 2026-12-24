//! #122 — the SAME plugin reached from two roots loads ONCE.
//!
//! A plugin installed into the cache and the same plugin sitting in the project's `.jack/plugin`
//! carry the same manifest `name`. Both roots loaded, so every hook in it fired twice: the
//! SessionStart context was injected twice, `--dump-hooks` showed every hook doubled, agents were
//! listed 23 times for 14 unique and skills 9 names twice.
//!
//! The rule the fix implements: **one plugin name = one root**, collapsed at ROOT RESOLUTION (so
//! every surface agrees), and **the closer scope wins** — an explicit `--plugin-dir` over the
//! project `.jack/plugin` over the installed cache. A dropped root is never silent: one line names
//! it and the version that won.
//!
//! `merge_plugin_hooks` keeps no dedupe of its own: two DIFFERENT plugins may legitimately hook the
//! same event, so only a name collision collapses.
//!
//! Two roots with **different** names both still load — that is the control the issue asks for, and
//! the property `plugin-load-path.md` §2.6 rests on.
//!
//! Every case drives the SHIPPED BINARY with `JACK_CONFIG_DIR`/`HOME` on a scratch home, like
//! `plugins_912.rs`. `--dump-skills --json` is the surface: its `plugin` member is an ARRAY pushed
//! once per root, so a duplicate shows up as a repeated element.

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
            std::env::temp_dir().join(format!("jack-122-{tag}-{}-{nanos}", std::process::id()));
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

/// One plugin root carrying a manifest and a single skill.
fn plugin_root(dir: &Path, name: &str, version: &str) {
    fs::create_dir_all(dir.join(".claude-plugin")).expect("manifest dir");
    fs::write(
        dir.join(".claude-plugin").join("plugin.json"),
        format!(r#"{{"name":"{name}","version":"{version}"}}"#),
    )
    .expect("manifest");
    fs::create_dir_all(dir.join("skills").join("probe")).expect("skill dir");
    fs::write(
        dir.join("skills").join("probe").join("SKILL.md"),
        "# probe\n",
    )
    .expect("skill");
}

/// Pin `root` into the installed lockfile under `<home>/plugins/<rel>`, the way `plugin install`
/// would — so the session appends it as an installed root on its own.
fn pin_installed(home: &Path, rel: &str, name: &str, version: &str) -> PathBuf {
    let root = home.join("plugins").join(rel);
    plugin_root(&root, name, version);
    let doc = serde_json::json!({
        "plugins": {
            rel: {
                "name": name,
                "source": "./src",
                "version": version,
                "digest": "0".repeat(64),
                "install_path": rel,
                "installed_at": "2026-12-10T00:00:00Z",
                "enabled": true
            }
        }
    });
    fs::create_dir_all(home.join("plugins")).expect("plugins dir");
    fs::write(
        home.join("plugins").join("installed.json"),
        serde_json::to_string_pretty(&doc).expect("serialise"),
    )
    .expect("lockfile");
    root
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

/// Record `home` as a TRUSTED workspace in the shape a real operator's record has — a JSON array of
/// canonical paths under the config home.
///
/// Needed since #866 gated the cwd's own plugin stores on workspace trust. Every fixture here runs
/// with the scratch root as its cwd and expects the project `.jack/plugin` to load, which only
/// happens once that tree is trusted — the posture an operator reaches by answering the prompt.
fn trust_workspace(home: &Path) {
    let canonical = fs::canonicalize(home).expect("canonicalise the scratch cwd");
    let body = serde_json::to_string(&vec![canonical.to_string_lossy().into_owned()])
        .expect("trust record is JSON");
    fs::write(home.join(jack_config::TRUST_RECORD_NAME), body).expect("write trust record");
}

/// The `plugin` array from one `--dump-skills --json` launch — the surface the duplicate shows on.
fn dumped_plugin_skills(home: &Path, dirs: &[&Path]) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    for dir in dirs {
        args.push("--plugin-dir".to_string());
        args.push(dir.to_string_lossy().into_owned());
    }
    args.push("--dump-skills".to_string());
    args.push("--json".to_string());
    let out = jack(home, &args);
    assert!(
        out.status.success(),
        "the dump must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&out.stdout).expect("dump-skills is JSON");
    parsed["plugin"]
        .as_array()
        .expect("`plugin` is an array")
        .iter()
        .map(|v| v.as_str().expect("skill names are strings").to_string())
        .collect()
}

/// The project `.jack/plugin` and the installed cache copy of the SAME plugin name load once.
///
/// The project root is passed (as a launch wrapper does) and the cache copy is pinned, so the two
/// roots really are both present. The project one is closer, so it wins.
#[test]
fn the_project_copy_wins_over_the_installed_copy_of_the_same_name() {
    let home = Scratch::new("project-wins");
    trust_workspace(&home.path);
    let project = home.path.join(".jack").join("plugin");
    plugin_root(&project, "dup", "2.0.0");
    pin_installed(&home.path, "cache/local/dup/1.0.0", "dup", "1.0.0");

    let got = dumped_plugin_skills(&home.path, &[project.as_path()]);
    assert_eq!(
        got,
        vec!["dup:probe".to_string()],
        "the same plugin name from two roots must load once: {got:?}"
    );
}

/// An explicit `--plugin-dir` outranks the project copy: the closer scope wins at the top tier too.
#[test]
fn an_explicit_plugin_dir_wins_over_the_project_copy() {
    let home = Scratch::new("flag-wins");
    trust_workspace(&home.path);
    let explicit = home.path.join("elsewhere");
    plugin_root(&explicit, "dup", "3.0.0");
    let project = home.path.join(".jack").join("plugin");
    plugin_root(&project, "dup", "2.0.0");

    // The explicit root is ordered first by the assembly regardless of argument order, and the
    // project tier is deduped against it — so passing both in the "wrong" order still loads once.
    let got = dumped_plugin_skills(&home.path, &[project.as_path(), explicit.as_path()]);
    assert_eq!(
        got,
        vec!["dup:probe".to_string()],
        "the explicit root must collapse the project copy: {got:?}"
    );
}

/// Two roots with DIFFERENT names both load — the control, and §2.6's premise.
#[test]
fn two_different_plugin_names_both_load() {
    let home = Scratch::new("distinct");
    let (a, b) = (home.path.join("a"), home.path.join("b"));
    plugin_root(&a, "ap", "1.0.0");
    plugin_root(&b, "bp", "1.0.0");

    let got = dumped_plugin_skills(&home.path, &[a.as_path(), b.as_path()]);
    assert_eq!(
        got,
        vec!["ap:probe".to_string(), "bp:probe".to_string()],
        "different names are not a collision and must both load: {got:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// The notice.
// ---------------------------------------------------------------------------------------------

/// One line names the dropped root and the version that won, so the operator can see what was
/// discarded. `--debug-file` is the sink; the dedupe runs long before the sink exists, so this also
/// pins that the buffered line is actually flushed.
#[test]
fn one_debug_line_names_the_dropped_root_and_the_winning_version() {
    let home = Scratch::new("notice");
    trust_workspace(&home.path);
    let project = home.path.join(".jack").join("plugin");
    plugin_root(&project, "dup", "2.0.0");
    let cache = pin_installed(&home.path, "cache/local/dup/1.0.0", "dup", "1.0.0");
    let log = home.path.join("debug.txt");

    let out = jack(
        &home.path,
        &[
            "--plugin-dir".to_string(),
            project.to_string_lossy().into_owned(),
            "--debug-file".to_string(),
            log.to_string_lossy().into_owned(),
            "--dump-skills".to_string(),
        ],
    );
    assert!(
        out.status.success(),
        "the run must succeed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let text = fs::read_to_string(&log).expect("the debug log must exist");
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("dropped duplicate plugin"))
        .collect();
    assert_eq!(lines.len(), 1, "exactly one duplicate line: {text}");
    assert!(
        lines[0].contains(&*cache.to_string_lossy()),
        "the line must name the dropped root: {lines:?}"
    );
    assert!(
        lines[0].contains("version 2.0.0 over 1.0.0"),
        "the line names the winning version over the dropped one: {lines:?}"
    );
}
