//! #356 — per-project plugin disable and enable, in ONE project record.
//!
//! `<cwd>/.jack/exclude-plugins` is the file the launch wrapper already reads for its personal
//! plugin toggle (`grep -qxF personal "$PWD/.jack/exclude-plugins"`): a bare plugin manifest name,
//! one per line, excludes that plugin in THIS project. Jack adopts it as its project-scope record
//! for BOTH directions over the user-wide plugin consent:
//!
//! * a bare name EXCLUDES a plugin that is enabled user-wide: it does not load in this project,
//!   while another cwd without the line still loads it;
//! * a `+<name>` line POSITIVELY ENABLES a plugin that is disabled user-wide: it loads in this
//!   project only and the user-wide pin stays disabled. The launcher's bare-name `grep -qxF` cannot
//!   match a `+`-prefixed line, so the two readers never disagree about an exclusion.
//!
//! Every case drives the SHIPPED BINARY (`CARGO_BIN_EXE_jack`) with `JACK_CONFIG_DIR`/`HOME` on a
//! scratch config home, like `plugins_741.rs`. `--dump-skills --json` is the surface: its `plugin`
//! member is an array of `<plugin>:<skill>` names built from the SAME root set a session loads, so
//! a plugin dropped by an exclusion — or added back by a positive project record — is visible
//! there. The cases compare a project that carries the record against a second project that does
//! not, so each assertion is "project scope changed THIS cwd", not "the plugin vanished".
//!
//! **cwd discipline.** Each test owns a fresh `Scratch` and its own `project-a`/`project-b` dirs.
//! The child's cwd is passed through `Command::current_dir` and the config home through the
//! child's env — nothing touches this test process's cwd or env, so the cases can run in parallel
//! without a mutex and nothing ever writes into the checkout.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

// The captured literals, resolved at RUN time rather than spelled here. jack-cli has no lib target,
// so a test target cannot `use` the crate's module; `#[path]` pulls the SAME source file in (the
// idiom `plugins_301.rs` uses), which keeps one definition of the names.
#[allow(dead_code)]
#[path = "../src/plugin_ident.rs"]
mod plugin_ident;

/// The one `<plugin>:<skill>` element the fixture plugin contributes to `--dump-skills --json`.
const WIDGET_SKILL: &str = "widget:demo";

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
            std::env::temp_dir().join(format!("jack-356-{tag}-{}-{nanos}", std::process::id()));
        assert!(
            path.starts_with(std::env::temp_dir()),
            "a scratch tree must live under the temp dir, never the checkout"
        );
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create scratch");
        Self { path }
    }

    /// A named subdirectory of this scratch tree, created and returned.
    fn dir(&self, name: &str) -> PathBuf {
        let dir = self.path.join(name);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    /// The scratch config home (the user store lives under it).
    fn home(&self) -> PathBuf {
        self.dir("home")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// One plugin root, with every component kind the compatibility report names.
fn plugin_root(dir: &Path, name: &str) {
    fs::create_dir_all(dir.join(plugin_ident::MANIFEST_DIR)).expect("manifest dir");
    fs::write(
        dir.join(plugin_ident::MANIFEST_DIR)
            .join(plugin_ident::PLUGIN_FILE),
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

/// Record the given scratch directories as TRUSTED workspaces in the shape a real operator's record
/// has — a JSON array of canonical paths under the config home.
///
/// Needed since #866 gated the cwd's own plugin stores on workspace trust. Each case here runs the
/// child with a scratch PROJECT dir as its cwd and expects that project's `.jack` record to load,
/// which only happens once that tree is trusted — the posture an operator reaches by answering the
/// prompt. Without it the record is still written and still read by `plugin disable`/`enable`, so
/// only the cases that go on to DUMP the loaded set go red.
///
/// Both projects are trusted, matching what an operator doing this by hand would answer for each:
/// the cases then grade the project record, not the trust posture (which `_866`'s own gate holds).
fn trust_workspace(home: &Path, dirs: &[&Path]) {
    let paths: Vec<String> = dirs
        .iter()
        .map(|d| {
            fs::canonicalize(d)
                .expect("canonicalise a scratch cwd")
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    let body = serde_json::to_string(&paths).expect("trust record is JSON");
    fs::write(home.join(jack_config::TRUST_RECORD_NAME), body).expect("write trust record");
}

/// Run `jack` with a scratch config home, in `cwd` (always a scratch project dir).
///
/// `cwd` is the child's own `current_dir` and the config home is the child's env, so nothing here
/// mutates the test process's global state: no mutex is needed and no project-layer write can land
/// in the crate directory.
fn jack(home: &Path, cwd: &Path, args: &[&str]) -> Output {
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

/// The `plugin` array from one `--dump-skills --json` launch in `cwd` — the set a session loads.
fn dumped_plugin_skills(home: &Path, cwd: &Path) -> Vec<String> {
    let out = jack(home, cwd, &["--dump-skills", "--json"]);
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

/// Whether the fixture plugin's skill is among a dump's plugin roots.
fn widget_loads(skills: &[String]) -> bool {
    skills.iter().any(|s| s == WIDGET_SKILL)
}

/// The project record at `<cwd>/.jack/exclude-plugins`, as raw text; missing reads as empty.
fn project_record(cwd: &Path) -> String {
    fs::read_to_string(cwd.join(".jack").join("exclude-plugins")).unwrap_or_default()
}

/// The user-wide pin's `enabled` flag, read from the store `jack plugin enable` writes.
fn user_pin_enabled(home: &Path, key: &str) -> bool {
    let path = home.join("plugins").join("installed.json");
    let body = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let doc: serde_json::Value = serde_json::from_str(&body).expect("lockfile is JSON");
    doc["plugins"][key]["enabled"]
        .as_bool()
        .unwrap_or_else(|| panic!("no `{key}` pin with an `enabled` flag: {doc}"))
}

/// Install the fixture plugin into the USER store (inert by spec §7: `enabled = false`).
fn install_user_wide(home: &Path, cwd: &Path, source: &Path, name: &str) {
    let source = source.to_str().expect("scratch path is UTF-8");
    let out = jack(home, cwd, &["plugin", "install", source]);
    assert!(
        out.status.success(),
        "install must succeed: {}",
        stderr_of(&out)
    );
    assert!(
        stdout_of(&out).contains(&format!("installed {name}@local")),
        "the install must pin `{name}@local`: {}",
        stdout_of(&out)
    );
}

/// Flip the USER-wide pin (the default scope), the consent both project directions act over.
fn set_user_enabled(home: &Path, cwd: &Path, name: &str, want: bool) {
    let verb = if want { "enable" } else { "disable" };
    let out = jack(home, cwd, &["plugin", verb, name]);
    assert!(
        out.status.success(),
        "user-scope `{verb}` must succeed: {}",
        stderr_of(&out)
    );
}

/// Install and user-enable `widget`: the baseline both project directions start from.
fn widget_enabled_user_wide(scratch: &Scratch) -> (PathBuf, PathBuf, PathBuf) {
    let home = scratch.home();
    let project_a = scratch.dir("project-a");
    let project_b = scratch.dir("project-b");
    let source = scratch.path.join("widget-src");
    plugin_root(&source, "widget");
    install_user_wide(&home, &project_a, &source, "widget");
    set_user_enabled(&home, &project_a, "widget", true);
    trust_workspace(&home, &[&project_a, &project_b]);
    (home, project_a, project_b)
}

/// Install `widget` into the user store WITHOUT enabling it: user-wide disabled, payload present.
fn widget_disabled_user_wide(scratch: &Scratch) -> (PathBuf, PathBuf, PathBuf) {
    let home = scratch.home();
    let project_a = scratch.dir("project-a");
    let project_b = scratch.dir("project-b");
    let source = scratch.path.join("widget-src");
    plugin_root(&source, "widget");
    install_user_wide(&home, &project_a, &source, "widget");
    trust_workspace(&home, &[&project_a, &project_b]);
    (home, project_a, project_b)
}

#[test]
fn a_project_exclusion_drops_a_user_enabled_plugin_only_in_that_project() {
    let scratch = Scratch::new("exclude");
    let (home, project_a, project_b) = widget_enabled_user_wide(&scratch);

    // Control: a user-enabled plugin loads in BOTH projects before any project record exists.
    let in_a = dumped_plugin_skills(&home, &project_a);
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(widget_loads(&in_a), "control: A must load it: {in_a:?}");
    assert!(widget_loads(&in_b), "control: B must load it: {in_b:?}");

    // Disable it at PROJECT scope in A only.
    let out = jack(
        &home,
        &project_a,
        &["plugin", "disable", "--scope", "project", "widget"],
    );
    assert!(
        out.status.success(),
        "disable --scope project must succeed: {}",
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("excluded in this project: widget"),
        "the verb must report the project exclusion: {stdout}"
    );

    // The record is the launcher's bare line, in A's own `.jack/`, and nowhere in B.
    assert_eq!(
        project_record(&project_a),
        "widget\n",
        "a project exclusion is the launcher's bare-name line"
    );
    assert!(
        !project_b.join(".jack").join("exclude-plugins").exists(),
        "the exclusion must not be written into another project"
    );
    // The user-wide consent is untouched: project scope acts over it, not on it.
    assert!(
        user_pin_enabled(&home, "widget@local"),
        "the user-wide pin must stay enabled"
    );

    // A no longer loads it; B still does.
    let in_a = dumped_plugin_skills(&home, &project_a);
    assert!(
        !widget_loads(&in_a),
        "a project exclusion must drop the plugin in THIS cwd: {in_a:?}"
    );
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(
        widget_loads(&in_b),
        "another cwd without the exclusion must still load it: {in_b:?}"
    );
}

#[test]
fn project_enable_undoes_the_exclusion_and_the_plugin_loads_again() {
    let scratch = Scratch::new("undo");
    let (home, project_a, project_b) = widget_enabled_user_wide(&scratch);

    let out = jack(
        &home,
        &project_a,
        &["plugin", "disable", "--scope", "project", "widget"],
    );
    assert!(
        out.status.success(),
        "disable --scope project must succeed: {}",
        stderr_of(&out)
    );
    assert_eq!(project_record(&project_a), "widget\n");
    let excluded = dumped_plugin_skills(&home, &project_a);
    assert!(
        !widget_loads(&excluded),
        "the exclusion must drop the plugin before the undo: {excluded:?}"
    );

    // `enable --scope project` on a user-ENABLED plugin is the undo: the exclusion line is removed.
    let out = jack(
        &home,
        &project_a,
        &["plugin", "enable", "--scope", "project", "widget"],
    );
    assert!(
        out.status.success(),
        "enable --scope project must succeed: {}",
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("enabled in this project: widget"),
        "the verb must report the project enable: {stdout}"
    );
    assert!(
        !project_record(&project_a)
            .lines()
            .any(|line| line.trim() == "widget"),
        "the exclusion line must be gone: {:?}",
        project_record(&project_a)
    );

    let in_a = dumped_plugin_skills(&home, &project_a);
    assert!(
        widget_loads(&in_a),
        "undoing the exclusion must load the plugin again: {in_a:?}"
    );
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(
        widget_loads(&in_b),
        "another cwd was never excluded and still loads it: {in_b:?}"
    );
}

#[test]
fn project_enable_loads_a_user_disabled_plugin_only_in_that_project() {
    let scratch = Scratch::new("positive");
    let (home, project_a, project_b) = widget_disabled_user_wide(&scratch);

    // Control: user-wide disabled means neither project loads it.
    let in_a = dumped_plugin_skills(&home, &project_a);
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(
        !widget_loads(&in_a),
        "control: a user-disabled plugin must not load in A: {in_a:?}"
    );
    assert!(
        !widget_loads(&in_b),
        "control: a user-disabled plugin must not load in B: {in_b:?}"
    );

    // Enable it at PROJECT scope in A: the positive record is written for A only.
    let out = jack(
        &home,
        &project_a,
        &["plugin", "enable", "--scope", "project", "widget"],
    );
    assert!(
        out.status.success(),
        "enable --scope project must succeed: {}",
        stderr_of(&out)
    );
    let stdout = stdout_of(&out);
    assert!(
        stdout.contains("enabled in this project: widget"),
        "the verb must report the project enable: {stdout}"
    );
    assert_eq!(
        project_record(&project_a),
        "+widget\n",
        "a positive project record is the `+<name>` line in the same file"
    );
    assert!(
        !project_b.join(".jack").join("exclude-plugins").exists(),
        "the positive record must not be written into another project"
    );
    // Project scope wins over user scope WITHOUT changing it: the user pin stays disabled.
    assert!(
        !user_pin_enabled(&home, "widget@local"),
        "the user-wide pin must stay disabled"
    );

    let in_a = dumped_plugin_skills(&home, &project_a);
    assert!(
        widget_loads(&in_a),
        "a positive project record must load the plugin in THIS cwd: {in_a:?}"
    );
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(
        !widget_loads(&in_b),
        "another cwd without the positive record must not load it: {in_b:?}"
    );
}

#[test]
fn project_disable_removes_a_positive_project_record() {
    let scratch = Scratch::new("remove-positive");
    let (home, project_a, project_b) = widget_disabled_user_wide(&scratch);

    let out = jack(
        &home,
        &project_a,
        &["plugin", "enable", "--scope", "project", "widget"],
    );
    assert!(
        out.status.success(),
        "enable --scope project must succeed: {}",
        stderr_of(&out)
    );
    assert_eq!(project_record(&project_a), "+widget\n");
    assert!(
        widget_loads(&dumped_plugin_skills(&home, &project_a)),
        "the positive record must load the plugin before it is disabled"
    );

    // `disable --scope project` on the same name removes the positive record.
    let out = jack(
        &home,
        &project_a,
        &["plugin", "disable", "--scope", "project", "widget"],
    );
    assert!(
        out.status.success(),
        "disable --scope project must succeed: {}",
        stderr_of(&out)
    );
    assert!(
        !project_record(&project_a)
            .lines()
            .any(|line| line.trim() == "+widget"),
        "the positive record line must be gone: {:?}",
        project_record(&project_a)
    );

    let in_a = dumped_plugin_skills(&home, &project_a);
    assert!(
        !widget_loads(&in_a),
        "after removing the positive record the plugin must not load in A: {in_a:?}"
    );
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(!widget_loads(&in_b), "and B never loaded it: {in_b:?}");
    assert!(
        !user_pin_enabled(&home, "widget@local"),
        "the user-wide pin must still be disabled"
    );
}

#[test]
fn a_hand_written_bare_line_excludes_the_plugin_like_the_disable_verb() {
    let scratch = Scratch::new("handwritten-bare");
    let (home, project_a, project_b) = widget_enabled_user_wide(&scratch);

    let in_a = dumped_plugin_skills(&home, &project_a);
    assert!(
        widget_loads(&in_a),
        "control: the user-enabled plugin loads in A before the hand edit: {in_a:?}"
    );

    // Hand-write the launcher's format — blank lines and `#` comments ignored, bare name excluded.
    let record = project_a.join(".jack").join("exclude-plugins");
    fs::create_dir_all(record.parent().expect("parent")).expect("project .jack dir");
    fs::write(&record, "# hand-written, the launcher's format\n\nwidget\n").expect("record");

    let in_a = dumped_plugin_skills(&home, &project_a);
    assert!(
        !widget_loads(&in_a),
        "a hand-written bare line must exclude the plugin exactly like the verb: {in_a:?}"
    );
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(
        widget_loads(&in_b),
        "another cwd without the line still loads it: {in_b:?}"
    );
    // The dump only reads: the hand-written line is preserved verbatim for the launcher's grep.
    assert_eq!(
        fs::read_to_string(&record).expect("record"),
        "# hand-written, the launcher's format\n\nwidget\n",
        "reading the record must not rewrite it"
    );
}

#[test]
fn a_hand_written_positive_line_loads_a_user_disabled_plugin_only_there() {
    let scratch = Scratch::new("handwritten-plus");
    let (home, project_a, project_b) = widget_disabled_user_wide(&scratch);

    let record = project_a.join(".jack").join("exclude-plugins");
    fs::create_dir_all(record.parent().expect("parent")).expect("project .jack dir");
    fs::write(&record, "# positive project record\n\n+widget\n").expect("record");

    let in_a = dumped_plugin_skills(&home, &project_a);
    assert!(
        widget_loads(&in_a),
        "a hand-written `+<name>` line must load a user-disabled plugin in this cwd: {in_a:?}"
    );
    let in_b = dumped_plugin_skills(&home, &project_b);
    assert!(
        !widget_loads(&in_b),
        "the same user-disabled plugin must stay absent in another cwd: {in_b:?}"
    );
    assert!(
        !user_pin_enabled(&home, "widget@local"),
        "the user-wide pin must stay disabled"
    );
}
