//! #882 acceptance: skills are read LIVE rather than frozen into a takeover snapshot, and a
//! project's hook wiring is carried over instead of dropped.
//!
//! Four properties, each driven through the shipped binary. The first two FAIL on the pre-#882
//! tree — they are the defect itself, not a restatement of the fix:
//!
//! 1. a skill added to the source install AFTER a takeover is still loaded (the snapshot froze the
//!    set, so a later skill simply never arrived);
//! 2. an EDIT of a source skill reaches Jack with no second takeover (the copy diverged silently);
//! 3. a skill already served live is `read live`, not copied, so nothing shadows the live one;
//! 4. a project's `settings.json` hooks land in `.jack/settings.json`, with their paths rewritten
//!    and an event Jack does not fire NAMED rather than silently dropped.
//!
//! Every run pins `JACK_CONFIG_DIR` AND `HOME` at scratch dirs: the live layer is resolved from
//! `$HOME`, so inheriting the machine's own home would load the operator's real skills.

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
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "jack-takeover-882-{tag}-{}-{nanos}",
            std::process::id()
        ));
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

/// Write one skill under `root` (already a `skills/` directory).
fn skill(root: &Path, name: &str, body: &str) {
    let dir = root.join(name);
    fs::create_dir_all(&dir).expect("skill dir");
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: the {name} skill\n---\n\n{body}\n"),
    )
    .expect("skill md");
}

/// Run `jack` with `HOME` and `JACK_CONFIG_DIR` pinned at scratch dirs and `cwd` at `cwd`.
fn jack(home: &Path, config: &Path, cwd: &Path, args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_jack"));
    cmd.args(args)
        .env("HOME", home)
        .env("JACK_CONFIG_DIR", config)
        .current_dir(cwd);
    // The env override would otherwise pick the CI machine's own source root.
    cmd.env_remove("CLAUDE_CONFIG_DIR");
    cmd.output().expect("run jack")
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// 1 and 2: a skill the source gains LATER still reaches Jack, and an edit reaches it too.
///
/// The takeover here happens FIRST, on a tree with one skill. The second skill and the edit are
/// made afterwards. On the pre-#882 tree the copy is all Jack ever loads, so the new name is absent
/// and the old body is stale.
#[test]
fn a_skill_added_after_a_takeover_still_loads_and_an_edit_is_seen() {
    let scratch = Scratch::new("live");
    let home = scratch.path.join("home");
    let config = scratch.path.join("cfg");
    let cwd = scratch.path.join("work");
    let src = home.join(".claude");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();

    skill(&src.join("skills"), "first-skill", "ORIGINAL-BODY");

    let out = jack(
        &home,
        &config,
        &cwd,
        &["takeover", "config", "--root", src.to_str().unwrap()],
    );
    assert!(out.status.success(), "{}", stderr_of(&out));

    // Both halves of the defect, applied to the source AFTER the takeover.
    skill(&src.join("skills"), "later-skill", "ADDED-AFTER-TAKEOVER");
    skill(&src.join("skills"), "first-skill", "EDITED-BODY");

    let listed = jack(&home, &config, &cwd, &["skills", "--json"]);
    assert!(listed.status.success(), "{}", stderr_of(&listed));
    let text = stdout_of(&listed);
    assert!(
        text.contains("later-skill"),
        "a skill added after the takeover must still load:\n{text}"
    );
    assert!(
        !text.contains("ORIGINAL-BODY"),
        "the listing carries no body, so a body here means something was inlined:\n{text}"
    );

    // The edit is in force: the body served for the edited skill is the NEW one.
    let invoked = jack(
        &home,
        &config,
        &cwd,
        &[
            "--invoke-tool",
            "Skill",
            "--input",
            "{\"name\":\"first-skill\"}",
        ],
    );
    assert!(invoked.status.success(), "{}", stderr_of(&invoked));
    let body = stdout_of(&invoked);
    assert!(
        body.contains("EDITED-BODY"),
        "an edit on the source side must reach Jack with no second takeover:\n{body}"
    );
}

/// 3: a skill served live is reported `read live` and is NOT copied, so the copy cannot shadow it.
#[test]
fn a_live_served_skill_is_reported_rather_than_copied() {
    let scratch = Scratch::new("nofreeze");
    let home = scratch.path.join("home");
    let config = scratch.path.join("cfg");
    let cwd = scratch.path.join("work");
    let src = home.join(".claude");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();

    skill(&src.join("skills"), "frozen-skill", "LIVE-BODY");

    let out = jack(
        &home,
        &config,
        &cwd,
        &["takeover", "config", "--root", src.to_str().unwrap()],
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let text = stdout_of(&out);

    assert!(
        text.contains("read live"),
        "the skip is reported with its named reason:\n{text}"
    );
    assert!(
        !config.join("skills").join("frozen-skill").exists(),
        "a live-served skill must not also be copied — the copy outranks and shadows it"
    );

    // ...and it is still LOADED, from the live root, labelled `source`.
    let listed = jack(&home, &config, &cwd, &["skills", "--json"]);
    let json = stdout_of(&listed);
    assert!(
        json.contains("frozen-skill"),
        "the live skill must still load:\n{json}"
    );
    assert!(
        json.contains("\"source\":\"source\"") || json.contains("\"source\": \"source\""),
        "the row is labelled as the source install's own:\n{json}"
    );
}

/// 4: project hooks are carried into `.jack/settings.json`, rewritten, and an unmappable event is
/// NAMED. The carried command must point at the destination, or it runs a script that is not there.
#[test]
fn the_projects_hook_wiring_is_carried_over() {
    let scratch = Scratch::new("hooks");
    let home = scratch.path.join("home");
    let config = scratch.path.join("cfg");
    let repo = scratch.path.join("repo");
    let src = repo.join(".claude");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&src).unwrap();

    let guard = src.join("hooks");
    fs::create_dir_all(&guard).unwrap();
    let script = guard.join("secret-guard.sh");
    fs::write(&script, "#!/bin/sh\nexit 0\n").unwrap();

    fs::write(
        src.join("settings.json"),
        serde_json::json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{ "type": "command", "command": script.display().to_string() }]
                }],
                // Jack does not fire this one, so it must be NAMED, never silently dropped.
                "PreCompact": [{ "hooks": [{ "type": "command", "command": "true" }] }]
            }
        })
        .to_string(),
    )
    .unwrap();

    let out = jack(
        &home,
        &config,
        &repo,
        &[
            "takeover",
            "config",
            "--root",
            src.to_str().unwrap(),
            "--project-only",
        ],
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let text = stdout_of(&out);
    assert!(
        text.contains("NO Jack equivalent") && text.contains("PreCompact"),
        "the unmappable event is named with its reason:\n{text}"
    );

    let settings = repo.join(".jack").join("settings.json");
    let carried =
        fs::read_to_string(&settings).expect("the hooks were carried into project settings");
    let value: serde_json::Value = serde_json::from_str(&carried).expect("valid JSON");
    let entries = value["hooks"]["PreToolUse"]
        .as_array()
        .expect("the PreToolUse wiring landed");
    let command = entries[0]["hooks"][0]["command"].as_str().unwrap();

    assert!(
        !command.contains(src.to_str().unwrap()),
        "the carried command still names the SOURCE path, which the repo may not keep:\n{command}"
    );
    assert!(
        command.contains(repo.join(".jack").to_str().unwrap()),
        "the carried command must be rewritten to the destination:\n{command}"
    );
    assert!(
        value["hooks"]["PreCompact"].is_null(),
        "an event with no Jack equivalent is not carried:\n{carried}"
    );
    // The matcher survived — it is what decides when the hook fires.
    assert_eq!(entries[0]["matcher"], "Bash", "{carried}");

    // A re-run is a no-op: the entry is not added twice.
    let again = jack(
        &home,
        &config,
        &repo,
        &[
            "takeover",
            "config",
            "--root",
            src.to_str().unwrap(),
            "--project-only",
        ],
    );
    assert!(again.status.success(), "{}", stderr_of(&again));
    let reread: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(
        reread["hooks"]["PreToolUse"].as_array().unwrap().len(),
        1,
        "a second run must not duplicate the entry:\n{reread}"
    );
}

/// A plugin payload's skills are NAMED, because they stay invisible until the plugin is enabled.
#[test]
fn a_plugins_skills_are_reported_with_what_will_keep_them_invisible() {
    let scratch = Scratch::new("plugin");
    let home = scratch.path.join("home");
    let config = scratch.path.join("cfg");
    let cwd = scratch.path.join("work");
    let src = scratch.path.join("src");
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&cwd).unwrap();

    // A recorded plugin whose payload carries one skill. The manifest is what makes the payload a
    // plugin root at all, so the installer accepts it.
    let payload = src.join("payload");
    let manifest = payload.join(".claude-plugin");
    fs::create_dir_all(&manifest).unwrap();
    fs::write(
        manifest.join("plugin.json"),
        "{\"name\":\"fleetops\",\"version\":\"1.2.3\"}",
    )
    .unwrap();
    skill(&payload.join("skills"), "fleet-ops", "FLEET-BODY");
    fs::create_dir_all(src.join("plugins")).unwrap();
    fs::write(
        src.join("plugins").join("installed_plugins.json"),
        serde_json::json!({
            "plugins": { "fleetops@store": [{
                "version": "1.2.3",
                "installPath": payload.display().to_string()
            }] }
        })
        .to_string(),
    )
    .unwrap();

    let out = jack(
        &home,
        &config,
        &cwd,
        &["takeover", "plugins", "--root", src.to_str().unwrap()],
    );
    assert!(out.status.success(), "{}", stderr_of(&out));
    let text = stderr_of(&out);

    // The exact new phrase, not just the two words: the older "installed but NOT enabled … `jack
    // plugin enable`" hint already carries `plugin enable`, so asserting on that alone would pass
    // on the pre-#882 tree and prove nothing.
    assert!(
        text.contains("carries 1 skill(s) that stay invisible until `jack plugin enable fleetops`"),
        "the carried skills are named, with why they are invisible:\n{text}"
    );
    assert!(
        text.contains("fleet-ops"),
        "the skill itself must be named, not only counted:\n{text}"
    );
}
