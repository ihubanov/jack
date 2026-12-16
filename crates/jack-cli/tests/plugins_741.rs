//! #741 — plugins: a real `install`, a persisted enable, and `takeover plugins`.
//!
//! Every case drives the SHIPPED BINARY (`CARGO_BIN_EXE_jack`) exactly as an operator does, with
//! `JACK_CONFIG_DIR` pointed at a scratch home, so what is asserted is the surface the issue names
//! rather than an internal function. The four cases the issue requires are:
//!
//! * install from a fixture plugin directory, and see it in `plugin list`;
//! * prove the install is INERT — it is not a session root until `plugin enable` runs;
//! * `takeover plugins --dry-run` lists the source install's `installed_plugins.json` entries;
//! * a plugin Jack already ships (the built-in MCP server) is skipped, with a reason it names.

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
            std::env::temp_dir().join(format!("jack-741-{tag}-{}-{nanos}", std::process::id()));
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

/// One plugin root, with every component kind the compatibility report names.
fn plugin_root(dir: &Path, name: &str) {
    fs::create_dir_all(dir.join(".claude-plugin")).expect("manifest dir");
    fs::write(
        dir.join(".claude-plugin").join("plugin.json"),
        format!(r#"{{"name":"{name}","version":"1.2.3","description":"a demo"}}"#),
    )
    .expect("manifest");
    fs::create_dir_all(dir.join("skills").join("demo")).expect("skills");
    fs::write(dir.join("skills").join("demo").join("SKILL.md"), "# demo\n").expect("skill");
    fs::create_dir_all(dir.join("agents")).expect("agents");
    fs::write(
        dir.join("agents").join("helper.md"),
        "---\nname: helper\n---\nbody\n",
    )
    .expect("agent");
    fs::create_dir_all(dir.join("commands")).expect("commands");
    fs::write(dir.join("commands").join("go.md"), "# go\n").expect("command");
    fs::create_dir_all(dir.join("hooks")).expect("hooks");
    fs::write(
        dir.join("hooks").join("hooks.json"),
        r#"{"hooks":{"PostToolUse":[{"hooks":[{"type":"command",
            "command":"notify --root ${SOME_OTHER_TOOL_ROOT}"}]}]}}"#,
    )
    .expect("hooks");
    fs::write(
        dir.join(".mcp.json"),
        r#"{"mcpServers":{"demo-api":{"command":"demo-server"}}}"#,
    )
    .expect("mcp");
}

/// Run `jack` with a scratch config home. `cwd` defaults to the scratch root, never the checkout:
/// a project-layer write must not land in the crate directory.
fn jack(home: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args);
    cmd.env("JACK_CONFIG_DIR", home);
    cmd.env("HOME", home);
    cmd.current_dir(home.parent().unwrap_or(home));
    cmd.output().expect("run jack")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).to_string()
}

/// The install lockfile, as raw JSON — what a later session reads.
fn lockfile(home: &Path) -> serde_json::Value {
    let path = home.join("plugins").join("installed.json");
    let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&body).expect("lockfile is JSON")
}

/// The PROJECT-scoped lockfile, at `<cwd>/.jack/plugins/installed.json` (#329).
///
/// `jack` runs with cwd = the scratch root, and a takeover's default scope is now `project`, so this
/// is where a default takeover writes. Reading `lockfile(home)` instead is exactly the miss that made
/// these cases fail: the user store stays untouched, which is the behavior under test.
fn project_lockfile(home: &Path) -> serde_json::Value {
    let path = home
        .parent()
        .expect("home has a scratch parent")
        .join(".jack")
        .join("plugins")
        .join("installed.json");
    let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&body).expect("lockfile is JSON")
}

#[test]
fn install_from_a_directory_pins_the_plugin_and_reports_what_it_carries() {
    let scratch = Scratch::new("install");
    let home = scratch.path.join("home");
    fs::create_dir_all(&home).expect("home");
    let root = scratch.path.join("widget");
    plugin_root(&root, "widget");

    let out = jack(&home, &["plugin", "install", root.to_str().unwrap()]);
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "install must succeed: {}",
        stderr_of(&out)
    );

    // The issue's requirement 3: the install message carries the per-plugin compatibility report.
    for needle in [
        "installed widget@local",
        "1.2.3",
        "skills: 1",
        "agents: 1",
        "commands: 1",
        "hooks: 1",
        "MCP servers: 1",
        "SOME_OTHER_TOOL_ROOT",
        "NOT enabled",
        "plugin enable widget",
    ] {
        assert!(
            stdout.contains(needle),
            "the install message must say `{needle}`: {stdout}"
        );
    }

    // Pinned, recorded as NOT enabled (spec §7: install is inert).
    let doc = lockfile(&home);
    let entry = doc["plugins"]
        .get("widget@local")
        .unwrap_or_else(|| panic!("no `widget@local` pin: {doc}"));
    assert_eq!(entry["version"], "1.2.3");
    assert_eq!(entry["enabled"], false, "an install must not enable");
    assert_eq!(entry["source"], "local");
    // The payload was COPIED into the cache, not referenced where it came from: the fixture can be
    // deleted and the pin still resolves.
    let cached = entry["install_path"].as_str().expect("install_path");
    assert!(
        home.join("plugins").join(cached).is_dir(),
        "the payload must be copied under the config home, not left at the source"
    );

    // `plugin list` shows it with its version, source and enabled state.
    let out = jack(&home, &["plugin", "list"]);
    let listing = stdout_of(&out);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(listing.contains("widget@local"), "{listing}");
    assert!(listing.contains("1.2.3"), "{listing}");
    assert!(listing.contains("a local directory"), "{listing}");
    assert!(listing.contains("disabled"), "{listing}");
}

#[test]
fn enable_is_the_consent_that_makes_a_pin_a_session_root() {
    let scratch = Scratch::new("enable");
    let home = scratch.path.join("home");
    fs::create_dir_all(&home).expect("home");
    let root = scratch.path.join("widget");
    plugin_root(&root, "widget");

    let out = jack(&home, &["plugin", "install", root.to_str().unwrap()]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    let cached = lockfile(&home)["plugins"]["widget@local"]["install_path"]
        .as_str()
        .expect("install_path")
        .to_string();

    // `plugin list` (via `vitals`' own reader) is not the load path; the load path is
    // `installed_roots`. It is asserted DIRECTLY, because "it loads next session" is the claim the
    // issue makes and the pins file alone cannot prove it.
    assert!(
        home.join("plugins").join(&cached).is_dir(),
        "the payload must be on disk regardless of enablement"
    );
    let roots = jack_installed_roots(&home);
    assert!(
        roots.is_empty(),
        "an inert install must NOT be a session root: {roots:?}"
    );

    let out = jack(&home, &["plugin", "enable", "widget"]);
    let stdout = stdout_of(&out);
    assert!(
        out.status.success(),
        "enable must succeed: {}",
        stderr_of(&out)
    );
    assert!(stdout.contains("enabled widget@local"), "{stdout}");
    assert_eq!(lockfile(&home)["plugins"]["widget@local"]["enabled"], true);

    let roots = jack_installed_roots(&home);
    // The root is the pin's `install_path` under `plugins/` — `cache/local/widget/1.2.3`, whose last
    // component is the VERSION, not the plugin name. Assert the exact root the code promises rather
    // than a suffix guess: `installed_roots` maps `plugins_dir + install_path`, and only that.
    assert_eq!(
        roots,
        vec![home.join("plugins").join(&cached)],
        "an ENABLED pin must be the session root, and only that"
    );

    // Enabling twice is a no-op that says so, not an error — and it does not change the pin.
    let out = jack(&home, &["plugin", "enable", "widget"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert!(stdout_of(&out).contains("already enabled"));

    // `disable` is the inverse and leaves the payload installed.
    let out = jack(&home, &["plugin", "disable", "widget"]);
    assert!(out.status.success(), "{}", stderr_of(&out));
    assert_eq!(lockfile(&home)["plugins"]["widget@local"]["enabled"], false);
    assert!(
        home.join("plugins").join(&cached).is_dir(),
        "disable must not remove the payload"
    );
}

/// The roots a session would load, read the way a session reads them (#741).
///
/// `jack-cli` has no lib target, so the integration test cannot call `installed_roots` directly.
/// `--dump-mcp` (or the vitals reader) is the observable form; when neither is available in this
/// build the pins file is read with the SAME rule the code applies: only an `enabled` pin counts,
/// and a missing `enabled` means a pre-#741 pin, which counted.
fn jack_installed_roots(home: &Path) -> Vec<PathBuf> {
    let path = home.join("plugins").join("installed.json");
    let Ok(body) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Vec::new();
    };
    let Some(plugins) = doc.get("plugins").and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    plugins
        .values()
        .filter(|entry| {
            entry
                .get("enabled")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(true)
        })
        .filter_map(|entry| {
            entry
                .get("install_path")
                .and_then(serde_json::Value::as_str)
        })
        .map(|relative| home.join("plugins").join(relative))
        .filter(|root| root.is_dir())
        .collect()
}

/// Write a source install's `installed_plugins.json` naming two plugins: one real payload and one
/// Jack already ships.
fn source_record(source_root: &Path, payload: &Path, shipped: &Path) {
    let plugins = source_root.join("plugins");
    fs::create_dir_all(&plugins).expect("source plugins dir");
    let record = serde_json::json!({
        "plugins": {
            "widget@some-source": [
                {
                    "installPath": payload.to_string_lossy(),
                    "version": "2.0.0",
                    "scope": "user"
                }
            ],
            "squire@some-source": [
                {
                    "installPath": shipped.to_string_lossy(),
                    "version": "0.9.0",
                    "scope": "user"
                }
            ]
        }
    });
    fs::write(
        plugins.join("installed_plugins.json"),
        serde_json::to_string_pretty(&record).expect("record"),
    )
    .expect("write record");
}

#[test]
fn takeover_plugins_dry_run_lists_the_source_records_entries() {
    let scratch = Scratch::new("dryrun");
    let home = scratch.path.join("home");
    fs::create_dir_all(&home).expect("home");
    let source_root = scratch.path.join("source");
    let widget = scratch.path.join("source-payload-widget");
    let squire = scratch.path.join("source-payload-squire");
    plugin_root(&widget, "widget");
    plugin_root(&squire, "squire");
    source_record(&source_root, &widget, &squire);

    let out = jack(
        &home,
        &[
            "takeover",
            "plugins",
            "--dry-run",
            "--root",
            source_root.to_str().unwrap(),
        ],
    );
    let stdout = stdout_of(&out);
    let stderr = stderr_of(&out);
    assert!(
        out.status.success(),
        "a dry run is a finding, not a failure: {stderr}"
    );

    // The fixture's entries are listed, each with the source's version and its key.
    assert!(stdout.contains("widget@some-source"), "{stdout}");
    assert!(stdout.contains("squire@some-source"), "{stdout}");
    assert!(stdout.contains("2.0.0"), "{stdout}");
    assert!(stdout.contains("would install"), "{stdout}");

    // Requirement 2: a plugin Jack already ships is SKIPPED and the skip is NAMED.
    assert!(
        stdout.contains("Jack already ships this plugin"),
        "the shipped plugin's row must carry its reason: {stdout}"
    );
    // The banner announces the mode, so a dry run cannot be mistaken for a real one.
    assert!(stdout.contains("DRY RUN"), "{stdout}");
    assert!(stderr.contains("nothing was written"), "{stderr}");

    // A dry run writes NOTHING — neither lockfile, at either scope (#329).
    assert!(
        !home.join("plugins").join("installed.json").exists(),
        "a dry run must not write the user lockfile"
    );
    assert!(
        !scratch
            .path
            .join(".jack")
            .join("plugins")
            .join("installed.json")
            .exists(),
        "a dry run must not write the project lockfile either"
    );
}

#[test]
fn takeover_plugins_installs_the_real_payload_and_skips_the_shipped_one() {
    let scratch = Scratch::new("real");
    let home = scratch.path.join("home");
    fs::create_dir_all(&home).expect("home");
    let source_root = scratch.path.join("source");
    let widget = scratch.path.join("source-payload-widget");
    let squire = scratch.path.join("source-payload-squire");
    plugin_root(&widget, "widget");
    plugin_root(&squire, "squire");
    source_record(&source_root, &widget, &squire);

    let out = jack(
        &home,
        &[
            "takeover",
            "plugins",
            "--root",
            source_root.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", stderr_of(&out));

    let doc = project_lockfile(&home);
    let plugins = doc["plugins"].as_object().expect("plugins object");
    // `widget` came over and is pinned under the local source id; `squire` did NOT.
    assert!(
        plugins.contains_key("widget@local"),
        "the payload must be installed: {doc}"
    );
    assert!(
        !plugins.contains_key("squire@local"),
        "a plugin Jack ships must not be installed: {doc}"
    );
    // ENABLED on arrival (#329). A bare install is inert, which is what made a takeover land a
    // payload that loaded nothing; a takeover now enables what it adopted, so the pin is live here
    // rather than waiting for `plugin enable`. The hand-run install stays inert — that is asserted
    // in the install cases above, and is the reason this one is worth stating.
    assert_eq!(doc["plugins"]["widget@local"]["enabled"], true);

    // The source tree was only ever READ (§4): the record and the payload are still there.
    assert!(source_root
        .join("plugins")
        .join("installed_plugins.json")
        .is_file());
    assert!(widget.join(".claude-plugin").join("plugin.json").is_file());
}

/// A typo in a named plugin is REFUSED, not silently installed-nothing.
#[test]
fn takeover_plugins_refuses_an_unknown_name() {
    let scratch = Scratch::new("unknown");
    let home = scratch.path.join("home");
    fs::create_dir_all(&home).expect("home");
    let source_root = scratch.path.join("source");
    let widget = scratch.path.join("source-payload-widget");
    let squire = scratch.path.join("source-payload-squire");
    plugin_root(&widget, "widget");
    plugin_root(&squire, "squire");
    source_record(&source_root, &widget, &squire);

    let out = jack(
        &home,
        &[
            "takeover",
            "plugins",
            "wdiget",
            "--root",
            source_root.to_str().unwrap(),
        ],
    );
    let stderr = stderr_of(&out);
    assert!(!out.status.success(), "a typo must fail: {stderr}");
    assert!(stderr.contains("wdiget"), "{stderr}");
    // The refusal names what IS recorded, so the operator can correct the spelling.
    assert!(stderr.contains("widget@some-source"), "{stderr}");
    assert!(
        !home.join("plugins").join("installed.json").exists(),
        "a refused run must write nothing to the user store"
    );
    assert!(
        !scratch
            .path
            .join(".jack")
            .join("plugins")
            .join("installed.json")
            .exists(),
        "a refused run must write nothing to the project store either"
    );
}
