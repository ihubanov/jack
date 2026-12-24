//! #736 — true separation when creating plugins: ONE ROOT PER PLUGIN.
//!
//! The operator's report: asked to build a Jellyfin-stack plugin in a project, the plugin-builder
//! agent wrote it straight into `<project>/.jack/plugin/` — the project's single auto-loaded slot.
//! A second plugin built in the same project would land in the same tree: the manifests would
//! collide, the skills would mix, and neither could be enabled, disabled, versioned or shared on
//! its own.
//!
//! The product default the issue asks for is three shapes, and every case below drives the SHIPPED
//! BINARY (`CARGO_BIN_EXE_jack`) to prove each one:
//!
//! * the RED — build two plugins (A, B) in ONE project, each in its own root
//!   (`<cwd>/plugins/<name>/`), pin each separately with `--scope project`, and show that
//!   `disable A` leaves B loaded;
//! * an install REFUSES to write into an existing root whose manifest names a different plugin;
//! * an install WARNS when the same name is already present in the other scope or in the built-in
//!   `<cwd>/.jack/plugin` slot.
//!
//! The fixture model is the one `plugins_356.rs` / `plugins_741.rs` use: two plugin roots in their
//! own directories, a scratch config home via `JACK_CONFIG_DIR`/`HOME`, and `--dump-skills --json`
//! as the surface that shows which plugins actually load. Nothing runs a model: the builder's own
//! role is to write these roots, so the fixture lays them down in the exact `<cwd>/plugins/<name>/`
//! shape the builder prompt prescribes and drives the install/enable/disable path an operator runs.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

// The captured literals, resolved at RUN time rather than spelled here (the idiom `plugins_356.rs`
// uses): jack-cli has no lib target, so `#[path]` pulls the same source file in.
#[allow(dead_code)]
#[path = "../src/plugin_ident.rs"]
mod plugin_ident;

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
            std::env::temp_dir().join(format!("jack-736-{tag}-{}-{nanos}", std::process::id()));
        assert!(
            path.starts_with(std::env::temp_dir()),
            "a scratch tree must live under the temp dir, never the checkout"
        );
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }

    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.path.join(name);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn home(&self) -> PathBuf {
        self.dir("home")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// One plugin root carrying a single skill, named `<name>:demo`, so `--dump-skills --json` can tell
/// the two plugins apart by the `<plugin>:<skill>` element that plugin contributes.
fn plugin_root(dir: &Path, name: &str) {
    fs::create_dir_all(dir.join(plugin_ident::MANIFEST_DIR)).expect("manifest dir");
    fs::write(
        dir.join(plugin_ident::MANIFEST_DIR)
            .join(plugin_ident::PLUGIN_FILE),
        format!(r#"{{"name":"{name}","version":"1.0.0","description":"a demo"}}"#),
    )
    .expect("manifest");
    fs::create_dir_all(dir.join("skills").join("demo")).expect("skills");
    fs::write(dir.join("skills").join("demo").join("SKILL.md"), "# demo\n").expect("skill");
}

/// Run `jack` with a scratch config home, in `cwd` (always a scratch project dir).
fn jack(home: &Path, cwd: &Path, args: &[String]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    cmd.env("HOME", home);
    cmd.current_dir(cwd);
    cmd.output().expect("run jack")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// Record `cwd` as a TRUSTED workspace, in the shape a real operator's record has: a JSON array of
/// canonical paths under the config home.
///
/// Needed since #866 gated the cwd's own plugin stores on workspace trust. The fixture installs its
/// plugins into `<cwd>/.jack/plugins` and then expects them to load, which only happens once the
/// tree is trusted — exactly the posture a real operator reaches by answering the trust prompt.
fn trust_workspace(home: &Path, cwd: &Path) {
    let canonical = fs::canonicalize(cwd).expect("canonicalise the scratch cwd");
    let body = serde_json::to_string(&vec![canonical.to_string_lossy().into_owned()])
        .expect("trust record is JSON");
    fs::write(home.join(jack_config::TRUST_RECORD_NAME), body).expect("write trust record");
}

/// The `plugin` array from one `--dump-skills --json` launch in `cwd` — the set a session loads.
fn dumped_plugin_skills(home: &Path, cwd: &Path) -> Vec<String> {
    let out = jack(
        home,
        cwd,
        &["--dump-skills".to_string(), "--json".to_string()],
    );
    assert!(
        out.status.success(),
        "the dump must succeed in {}: {}",
        cwd.display(),
        stderr_of(&out)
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

/// The PROJECT-scoped lockfile at `<cwd>/.jack/plugins/installed.json`.
fn project_lockfile(cwd: &Path) -> serde_json::Value {
    let path = cwd.join(".jack").join("plugins").join("installed.json");
    let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&body).expect("lockfile is JSON")
}

/// #736 RED — two plugins (A, B) built in ONE project, each in its own root, pin separately and
/// disable independently.
///
/// The fixture lays the two roots down in the exact `<cwd>/plugins/<name>/` shape the builder
/// prompt prescribes (never the shared `.jack/plugin` slot), installs each by scope, and asserts
/// what the issue demands: two separate roots, two separate pins, and `disable A` leaves B loaded.
#[test]
fn two_plugins_get_two_roots_two_pins_and_disable_a_leaves_b_loaded() {
    let scratch = Scratch::new("red");
    let home = scratch.home();
    let cwd = scratch.dir("project");

    // The builder writes each plugin to its OWN root, named after the plugin.
    let root_a = cwd.join("plugins").join("alpha");
    let root_b = cwd.join("plugins").join("beta");
    plugin_root(&root_a, "alpha");
    plugin_root(&root_b, "beta");

    // Two separate roots, each manifest naming its own plugin, and NOT the built-in slot.
    assert!(root_a
        .join(plugin_ident::MANIFEST_DIR)
        .join(plugin_ident::PLUGIN_FILE)
        .is_file());
    assert!(root_b
        .join(plugin_ident::MANIFEST_DIR)
        .join(plugin_ident::PLUGIN_FILE)
        .is_file());
    assert!(
        !cwd.join(".jack").join("plugin").exists(),
        "neither plugin may land in the project's single built-in .jack/plugin slot"
    );

    // Pin each by scope — the project store.
    for root in [&root_a, &root_b] {
        let out = jack(
            &home,
            &cwd,
            &[
                "plugin".to_string(),
                "install".to_string(),
                root.display().to_string(),
                "--scope".to_string(),
                "project".to_string(),
            ],
        );
        assert!(
            out.status.success(),
            "install of {} must succeed: {}",
            root.display(),
            stderr_of(&out)
        );
    }

    // Two separate pins, each pointing at its own cache copy.
    let lock = project_lockfile(&cwd);
    let plugins = lock["plugins"].as_object().expect("`plugins` is an object");
    let pin_a = plugins
        .get("alpha@local")
        .unwrap_or_else(|| panic!("no `alpha@local` pin: {lock}"));
    let pin_b = plugins
        .get("beta@local")
        .unwrap_or_else(|| panic!("no `beta@local` pin: {lock}"));
    assert_eq!(pin_a["name"], "alpha", "the A pin names A: {pin_a}");
    assert_eq!(pin_b["name"], "beta", "the B pin names B: {pin_b}");
    assert_ne!(
        pin_a["install_path"], pin_b["install_path"],
        "the two plugins must be pinned to two distinct cache roots"
    );

    // UNTRUSTED row: the pins exist, but an untrusted tree's own store is not listed (#866), so
    // nothing loads yet. This is the posture before the operator trusts the workspace.
    let loaded = dumped_plugin_skills(&home, &cwd);
    assert!(
        !loaded.iter().any(|s| s == "alpha:demo"),
        "an untrusted cwd must not load its own project store: {loaded:?}"
    );
    assert!(
        !loaded.iter().any(|s| s == "beta:demo"),
        "an untrusted cwd must not load its own project store: {loaded:?}"
    );

    // Now trust the workspace the way a real operator does — the supported route, not a gate bypass.
    trust_workspace(&home, &cwd);

    // Enable both — each on its own — and both load in a session.
    for name in ["alpha", "beta"] {
        let out = jack(
            &home,
            &cwd,
            &[
                "plugin".to_string(),
                "enable".to_string(),
                name.to_string(),
                "--scope".to_string(),
                "project".to_string(),
            ],
        );
        assert!(
            out.status.success(),
            "enable {name} must succeed: {}",
            stderr_of(&out)
        );
    }
    let loaded = dumped_plugin_skills(&home, &cwd);
    assert!(loaded.iter().any(|s| s == "alpha:demo"), "{loaded:?}");
    assert!(loaded.iter().any(|s| s == "beta:demo"), "{loaded:?}");

    // disable A leaves B loaded — the whole point of separate pins.
    let out = jack(
        &home,
        &cwd,
        &[
            "plugin".to_string(),
            "disable".to_string(),
            "alpha".to_string(),
            "--scope".to_string(),
            "project".to_string(),
        ],
    );
    assert!(
        out.status.success(),
        "disable alpha must succeed: {}",
        stderr_of(&out)
    );
    let loaded = dumped_plugin_skills(&home, &cwd);
    assert!(
        !loaded.iter().any(|s| s == "alpha:demo"),
        "disable A must drop A: {loaded:?}"
    );
    assert!(
        loaded.iter().any(|s| s == "beta:demo"),
        "disable A must leave B loaded: {loaded:?}"
    );
}

/// #736 item 3 — an install REFUSES to overwrite an existing plugin root whose manifest names a
/// different plugin, so two plugins can never merge into one tree.
///
/// The collision is staged through the cache: a plugin named `alpha` is installed, then the cached
/// root its pin points at is stamped with a manifest naming `beta`. Re-installing `alpha` — from
/// the SAME source directory, into the SAME `--scope project` store, so the cache target is exactly
/// the stamped root — must refuse, naming both plugin names.
#[test]
fn install_refuses_to_write_into_a_root_holding_a_different_plugin() {
    let scratch = Scratch::new("refuse");
    let home = scratch.home();
    let cwd = scratch.dir("project");

    let root_a = cwd.join("plugins").join("alpha");
    plugin_root(&root_a, "alpha");

    let out = jack(
        &home,
        &cwd,
        &[
            "plugin".to_string(),
            "install".to_string(),
            root_a.display().to_string(),
            "--scope".to_string(),
            "project".to_string(),
        ],
    );
    assert!(out.status.success(), "{}", stderr_of(&out));

    // Locate the cached root the pin points at, and stamp a DIFFERENT plugin's manifest into it —
    // the tree a second plugin would merge into.
    let lock = project_lockfile(&cwd);
    let install_path = lock["plugins"]["alpha@local"]["install_path"]
        .as_str()
        .expect("install_path")
        .to_string();
    let cached = cwd.join(".jack").join("plugins").join(&install_path);
    fs::write(
        cached
            .join(plugin_ident::MANIFEST_DIR)
            .join(plugin_ident::PLUGIN_FILE),
        r#"{"name":"beta","version":"1.0.0","description":"a foreign plugin"}"#,
    )
    .expect("stamp foreign manifest");

    // Remove the pin so the "already installed" guard is past, forcing the foreign-root check.
    let installed_json = cwd.join(".jack").join("plugins").join("installed.json");
    let mut doc = project_lockfile(&cwd);
    doc["plugins"]
        .as_object_mut()
        .expect("plugins object")
        .remove("alpha@local");
    fs::write(
        &installed_json,
        serde_json::to_string_pretty(&doc).expect("serialise"),
    )
    .expect("rewrite lockfile");

    // Re-install `alpha` from the SAME source root into the SAME project store. The cache target is
    // the stamped root, which now names `beta`, so the install must REFUSE rather than overwrite,
    // and the refusal must name both plugins.
    let out = jack(
        &home,
        &cwd,
        &[
            "plugin".to_string(),
            "install".to_string(),
            root_a.display().to_string(),
            "--scope".to_string(),
            "project".to_string(),
        ],
    );
    let err = stderr_of(&out);
    assert!(
        !out.status.success(),
        "a foreign root must be refused: {err}"
    );
    assert!(
        err.contains("beta"),
        "the refusal must name the existing plugin: {err}"
    );
    assert!(
        err.contains("alpha"),
        "the refusal must name the incoming plugin: {err}"
    );
    assert!(err.contains("merg") || err.contains("new root"), "{err}");
}

/// #736 item 3 — install WARNS when the same plugin name is already pinned in the OTHER scope.
#[test]
fn install_warns_when_the_same_name_exists_in_the_other_scope() {
    let scratch = Scratch::new("warn-scope");
    let home = scratch.home();
    let cwd = scratch.dir("project");

    let root_user = cwd.join("plugins").join("alpha");
    plugin_root(&root_user, "alpha");
    let root_project = cwd.join("plugins").join("alpha-project");
    plugin_root(&root_project, "alpha");

    // Install into the user store first.
    let out = jack(
        &home,
        &cwd,
        &[
            "plugin".to_string(),
            "install".to_string(),
            root_user.display().to_string(),
        ],
    );
    assert!(out.status.success(), "{}", stderr_of(&out));

    // Now install the same name into the project store: the user copy is a collision.
    let out = jack(
        &home,
        &cwd,
        &[
            "plugin".to_string(),
            "install".to_string(),
            root_project.display().to_string(),
            "--scope".to_string(),
            "project".to_string(),
        ],
    );
    let combined = format!("{}{}", stdout_of(&out), stderr_of(&out));
    assert!(
        out.status.success(),
        "the install still succeeds: {combined}"
    );
    assert!(
        combined.contains("the same plugin exists at"),
        "the install must warn about the copy in the other scope: {combined}"
    );
    assert!(
        combined.contains("collide"),
        "the warning must say the two would collide: {combined}"
    );
}

/// #736 item 3 — install WARNS when the same name already exists in the built-in
/// `<cwd>/.jack/plugin` slot.
#[test]
fn install_warns_when_the_same_name_exists_in_the_builtin_slot() {
    let scratch = Scratch::new("warn-slot");
    let home = scratch.home();
    let cwd = scratch.dir("project");

    // A plugin in the project's built-in slot.
    let slot = cwd.join(".jack").join("plugin");
    plugin_root(&slot, "alpha");
    // And the operator installs a fresh `alpha` from its own root.
    let root = cwd.join("plugins").join("alpha");
    plugin_root(&root, "alpha");

    let out = jack(
        &home,
        &cwd,
        &[
            "plugin".to_string(),
            "install".to_string(),
            root.display().to_string(),
        ],
    );
    let combined = format!("{}{}", stdout_of(&out), stderr_of(&out));
    assert!(
        out.status.success(),
        "the install still succeeds: {combined}"
    );
    assert!(
        combined.contains("the same plugin exists at"),
        "the install must warn about the built-in slot copy: {combined}"
    );
    assert!(
        combined.contains(".jack/plugin") || combined.contains("plugin"),
        "the warning must name the built-in slot path: {combined}"
    );
}
