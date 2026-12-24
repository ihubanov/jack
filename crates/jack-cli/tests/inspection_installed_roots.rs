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
        // #883 M2: a declared MCP server, so `--dump-mcp` has a row to report.
        self.write(
            &root,
            ".mcp.json",
            r#"{"mcpServers":{"probe-srv":{"command":"python3","args":["s.py"]}}}"#,
        );
        self.write(
            &self.cfg().join("plugins"),
            "installed.json",
            r#"{"schema":1,"plugins":{"probe@local":{"name":"probe","source":"local","version":"1.0.0","digest":"sha256:deadbeef","install_path":"probe-1.0.0","installed_at":"","enabled":true}}}"#,
        );
        self
    }

    /// Fabricate the same plugin, but installed into THIS PROJECT's store (`<cwd>/.jack/plugins`)
    /// rather than the user one — the tree a clone brings with it (#866 F1).
    fn with_project_store_plugin(&self) -> &Self {
        let root = self.project_installed_root();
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
            "hooks/hooks.json",
            r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"echo pre"}]}]}}"#,
        );
        // #883 M2: a declared MCP server, so the spawn surfaces have a row to report.
        self.write(
            &root,
            ".mcp.json",
            r#"{"mcpServers":{"probe-srv":{"command":"python3","args":["s.py"]}}}"#,
        );
        self.write(
            &self.cwd().join(jack_config::PROJECT_SETTINGS_DIR).join("plugins"),
            "installed.json",
            r#"{"schema":1,"plugins":{"probe@local":{"name":"probe","source":"local","version":"1.0.0","digest":"sha256:deadbeef","install_path":"probe-1.0.0","installed_at":"","enabled":true}}}"#,
        );
        self
    }

    /// Record this scratch cwd as TRUSTED, in the shipped record's shape: a JSON array of
    /// canonical paths under the config home.
    fn trust_cwd(&self) {
        let canonical = std::fs::canonicalize(self.cwd()).unwrap();
        let body = serde_json::to_string(&vec![canonical.to_string_lossy().into_owned()]).unwrap();
        std::fs::write(self.cfg().join(jack_config::TRUST_RECORD_NAME), body).unwrap();
    }

    fn cwd(&self) -> PathBuf {
        self.root.join("cwd")
    }

    /// The project plugin TIER — `<cwd>/.jack/plugin` — carrying one agent. This is the directory a
    /// launch wrapper passes as `--plugin-dir`, and the one the trust gate has to recognise however
    /// it is spelled (#883 F1).
    fn with_project_plugin_tier(&self) -> PathBuf {
        let tier = self
            .cwd()
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("plugin");
        self.write(
            &tier,
            &format!("{}/plugin.json", plugin_ident::MANIFEST_DIR),
            r#"{"name":"probe","version":"2.0.0"}"#,
        );
        self.write(
            &tier,
            "agents/genie.md",
            "---\nname: genie\ndescription: fabricated project-tier agent\n---\nYou are the genie.\n",
        );
        tier
    }

    /// The project store's payload root: `<cwd>/.jack/plugins/<install_path>`.
    fn project_installed_root(&self) -> PathBuf {
        self.cwd()
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("plugins")
            .join("probe-1.0.0")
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

/// #866 F1: the PROJECT store is a trust boundary. A clone brings `.jack/plugins` with it, so
/// until the workspace is trusted the inspection surfaces must not report that store — the same
/// rule project settings and hooks already follow. Once trusted, the same tree lists it.
#[test]
fn the_project_store_is_listed_only_in_a_trusted_workspace() {
    let s = Scratch::new("trust");
    s.with_project_store_plugin();

    // UNTRUSTED: no trust record at all. The plugin is installed in the cwd's own store and
    // enabled, so nothing but the trust gate can keep it out.
    let (code, roster, err) = s.jack(&["agents"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    assert!(
        !roster.contains("probe:genie"),
        "an untrusted cwd's store was listed by `jack agents`: {roster}"
    );
    let (code, hooks, err) = s.jack(&["hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(
        hooks["total"], 0,
        "an untrusted cwd's store was listed by `jack hooks`: {hooks}"
    );

    // TRUSTED: the identical tree, with the cwd recorded trusted, lists the plugin.
    s.trust_cwd();
    let (code, roster, err) = s.jack(&["agents"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    assert!(
        roster.contains("probe:genie"),
        "a trusted cwd's store must still be listed: {roster}"
    );
    let (code, hooks, err) = s.jack(&["hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(
        hooks["total"], 1,
        "a trusted cwd's store must still be listed: {hooks}"
    );
}

/// #866 F2 (the security half): the project's `exclude-plugins` must keep an EXCLUDED plugin out,
/// and its `+<name>` record must bring a disabled one back. The exclusion filter is what stops a
/// plugin the operator turned off re-appearing through another project.
#[test]
fn the_project_exclude_list_filters_the_listing_both_ways() {
    let s = Scratch::new("exclude");
    s.with_installed_plugin();

    // Baseline: with no exclusion, the enabled user-wide plugin is listed.
    let (code, hooks, err) = s.jack(&["hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(hooks["total"], 1, "baseline: {hooks}");

    // A bare name EXCLUDES it, even though the pin is still enabled.
    s.write(
        &s.cwd().join(jack_config::PROJECT_SETTINGS_DIR),
        "exclude-plugins",
        "probe\n",
    );
    let (code, hooks, err) = s.jack(&["hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(
        hooks["total"], 0,
        "an excluded plugin must be dropped from the listing: {hooks}"
    );

    // The second half: a DISABLED pin, re-enabled for this project only by `+probe`, returns. That
    // record is the PROJECT's, so the cwd is trusted first (the same gate F1 puts on it).
    let t = Scratch::new("posenable");
    t.with_installed_plugin();
    t.trust_cwd();
    t.write(
        &t.cfg().join("plugins"),
        "installed.json",
        r#"{"schema":1,"plugins":{"probe@local":{"name":"probe","source":"local","version":"1.0.0","digest":"sha256:deadbeef","install_path":"probe-1.0.0","installed_at":"","enabled":false}}}"#,
    );
    let (code, hooks, err) = t.jack(&["hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(
        hooks["total"], 0,
        "a disabled pin is not listed without a `+name` record: {hooks}"
    );
    t.write(
        &t.cwd().join(jack_config::PROJECT_SETTINGS_DIR),
        "exclude-plugins",
        "+probe\n",
    );
    let (code, hooks, err) = t.jack(&["hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {err}");
    let hooks: serde_json::Value = serde_json::from_str(&hooks).expect("hooks JSON");
    assert_eq!(
        hooks["total"], 1,
        "`+probe` must positively enable the disabled plugin here: {hooks}"
    );
}

/// #883 F1: the gate must not depend on HOW the project tier is spelled.
///
/// `session_plugin_roots` split the flag's roots from the project tier by exact string equality, so
/// only the absolute spelling landed in the gated arm. `.jack/plugin` (relative), a trailing slash,
/// or a symlink to the store all compared unequal, fell through to the `explicit` arm, and were
/// listed in an UNTRUSTED workspace — one store, two postures, decided by the wrapper's spelling.
/// A `--plugin-dir` that RESOLVES to the cwd's own store is that store and must be gated.
#[test]
fn the_project_tier_is_gated_however_its_path_is_spelled() {
    let s = Scratch::new("spellings");
    let tier = s.with_project_plugin_tier();
    let absolute = tier.display().to_string();
    let symlink = s.cwd().join("store-link");
    std::os::unix::fs::symlink(&tier, &symlink).unwrap();
    let symlink = symlink.display().to_string();
    let trailing = format!("{absolute}/");

    // Every spelling, and the roster each must produce. The absolute one is the control: it was the
    // single spelling the old equality happened to classify correctly.
    let spellings = [
        ("absolute", absolute.as_str()),
        ("relative", ".jack/plugin"),
        ("trailing slash", trailing.as_str()),
        ("symlink", symlink.as_str()),
    ];

    // UNTRUSTED: no record at all. Each spelling must still be held out of the roster.
    for (what, spelling) in spellings {
        let (code, roster, err) = s.jack(&["--plugin-dir", spelling, "agents"]);
        assert_eq!(code, Some(0), "{what}: stderr: {err}");
        assert!(
            !roster.contains("probe:genie"),
            "an untrusted cwd's store was listed via the {what} spelling: {roster}"
        );
    }

    // TRUSTED: the identical spellings must now each list it — the gate, not a broken path, was what
    // held them back.
    s.trust_cwd();
    for (what, spelling) in spellings {
        let (code, roster, err) = s.jack(&["--plugin-dir", spelling, "agents"]);
        assert_eq!(code, Some(0), "{what}: stderr: {err}");
        assert!(
            roster.contains("probe:genie"),
            "a trusted cwd's store must list via the {what} spelling: {roster}"
        );
    }
}

/// #883 M1: the gate must cover the project STORE (`<cwd>/.jack/plugins`), not just the tier.
///
/// F1 resolved the tier and stopped there, so the same bypass survived one directory over: a
/// `--plugin-dir` naming an installed pin under `<cwd>/.jack/plugins/<install_path>` resolves
/// unequal to `.jack/plugin`, lands in the `explicit` arm, and was listed in an untrusted clone.
/// That is the shape a launch wrapper passes — `installed_roots` hands it exactly these paths.
/// The fix resolves each root against the store too, so a root INSIDE the store is the store's.
#[test]
fn a_project_store_pin_passed_as_a_plugin_dir_is_gated_however_it_is_spelled() {
    let s = Scratch::new("store-spellings");
    s.with_project_store_plugin();
    let absolute = s.project_installed_root().display().to_string();
    let symlink = s.cwd().join("pin-link");
    std::os::unix::fs::symlink(s.project_installed_root(), &symlink).unwrap();
    let symlink = symlink.display().to_string();
    let trailing = format!("{absolute}/");

    // The absolute path is the control: it is the spelling a wrapper would emit, and the one that
    // already read as explicit under F1.
    let spellings = [
        ("absolute", absolute.as_str()),
        ("relative", ".jack/plugins/probe-1.0.0"),
        ("trailing slash", trailing.as_str()),
        ("symlink", symlink.as_str()),
    ];

    // UNTRUSTED: no record at all. The pin must not be listed by any spelling.
    for (what, spelling) in spellings {
        let (code, roster, err) = s.jack(&["--plugin-dir", spelling, "agents"]);
        assert_eq!(code, Some(0), "{what}: stderr: {err}");
        assert!(
            !roster.contains("probe:genie"),
            "an untrusted cwd's project STORE was listed via the {what} spelling: {roster}"
        );
    }

    // TRUSTED: the identical spellings must each list it, so the gate was the only thing holding
    // them back rather than a path that never resolved.
    s.trust_cwd();
    for (what, spelling) in spellings {
        let (code, roster, err) = s.jack(&["--plugin-dir", spelling, "agents"]);
        assert_eq!(code, Some(0), "{what}: stderr: {err}");
        assert!(
            roster.contains("probe:genie"),
            "a trusted cwd's project STORE must list via the {what} spelling: {roster}"
        );
    }
}

/// #883 M2: a withheld root is NOT always cwd-scoped, so re-deriving the skip from the path called
/// a held-back server startable.
///
/// The reporting surfaces are handed the UNION — kept roots, then withheld ones — but the skip
/// marker was `cwd_scoped && !trusted`, and `cwd_scoped` is `is_cwd_scoped(cwd, path)`, which is
/// FALSE for anything that resolves outside the cwd. A withheld root can be exactly that: this
/// project store is a symlink to a directory elsewhere, so its pin is held back hard while its path
/// reads as external. Both surfaces then said `skipped: false` / "started" about a server the gate
/// had already held, which is the M1 defect one level up.
///
/// The fix carries withhold-ness on the row from which root it came, instead of re-deriving it.
///
/// This half drives the DUMP surface (ungated, so a default build runs it). The `mcp list` half is
/// its own test below, because the `mcp` subcommand sits behind `live-transport`.
#[test]
fn a_withheld_store_pin_outside_the_cwd_is_reported_withheld_by_dump_mcp() {
    let s = Scratch::new("withheld-store");
    // The project store as a symlink to a tree outside the cwd, so its pins resolve external.
    let outside = s.root.join("outside-store");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(s.cwd().join(jack_config::PROJECT_SETTINGS_DIR)).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        s.cwd()
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("plugins"),
    )
    .unwrap();
    s.with_project_store_plugin();
    // The pin spelled the way it resolves OUTSIDE the cwd. That is the whole point: the store is
    // recognised by where it resolves, so the root is withheld, but `is_cwd_scoped` on this spelling
    // is false — which is what made the old marker report it startable.
    let pin = outside.join("probe-1.0.0").display().to_string();

    // UNTRUSTED: the pin is passed as a wrapper would pass it, and the gate holds it back.
    let (code, stdout, stderr) = s.jack(&["--plugin-dir", &pin, "--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("dump JSON");
    let rows = parsed.as_array().expect("an array of servers");
    let row = rows
        .iter()
        .find(|row| row["name"].as_str() == Some("plugin_probe_probe-srv"))
        .unwrap_or_else(|| panic!("the held-back server must still be LISTED: {stdout}"));
    assert_eq!(
        row["skipped"],
        serde_json::json!(true),
        "a withheld store pin must be marked withheld, not startable: {stdout}"
    );
    assert!(
        stderr.contains("plugin_probe_probe-srv") && stderr.contains("not trusted"),
        "the withheld server must be named the way `mcp list` names it: {stderr}"
    );

    // The same flag is what `mcp list` reads; that surface is driven by its own test below, because
    // the `mcp` subcommand sits behind `live-transport` and a default build compiles it out.

    // TRUSTED: the same command, same pin, now startable — so the gate was what held it, not a
    // path that never resolved.
    s.trust_cwd();
    let (code, stdout, stderr) = s.jack(&["--plugin-dir", &pin, "--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).expect("dump JSON");
    let row = parsed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"].as_str() == Some("plugin_probe_probe-srv"))
        .unwrap_or_else(|| panic!("trusted: {stdout}"));
    assert_eq!(
        row["skipped"],
        serde_json::json!(false),
        "once trusted the same pin is startable: {stdout}"
    );
}

/// The SECOND surface on the same predicate: `mcp list`. Driven separately because the `mcp`
/// subcommand sits behind `live-transport`, so a default build compiles it out (the `tui_pty` false
/// pass shape — this only runs under `--features live-transport`).
///
/// The flag is REFUSED on the `mcp` arm (#280, `plugin_dir_is_refused_on_the_mcp_arm_280`), so the
/// external spelling the dump half uses is unreachable here: the pin arrives through the project
/// store's `installed_roots`, which is spelled `<cwd>/.jack/plugins/<install_path>` and therefore
/// reads cwd-scoped however the store resolves. What this buys is the agreement the issue is about —
/// the same held server, the same words, on the surface that actually spawns — plus the trusted
/// direction, so a break that gated everything is caught.
///
/// The assertion is on the marker, not on a live handshake: an unreachable `python3` still prints
/// its row without "Not started", which is the distinction at stake.
#[cfg(feature = "live-transport")]
#[test]
fn mcp_list_and_dump_mcp_agree_about_the_withheld_project_store_server() {
    let s = Scratch::new("withheld-store-mcp-list");
    // The store symlinked outside the cwd, the same shape as the dump half.
    let outside = s.root.join("outside-store");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::create_dir_all(s.cwd().join(jack_config::PROJECT_SETTINGS_DIR)).unwrap();
    std::os::unix::fs::symlink(
        &outside,
        s.cwd()
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("plugins"),
    )
    .unwrap();
    s.with_project_store_plugin();

    let (code, stdout, stderr) = s.jack(&["mcp", "list"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let line = |stdout: &str| {
        stdout
            .lines()
            .find(|line| line.starts_with("plugin_probe_probe-srv:"))
            .map(str::to_owned)
            .unwrap_or_else(|| panic!("the held-back server must still be LISTED: {stdout}"))
    };
    assert!(
        line(&stdout).contains("Not started"),
        "a withheld store pin must read as not started: {stdout}"
    );
    assert!(
        stderr.contains("plugin_probe_probe-srv") && stderr.contains("not trusted"),
        "the withheld server must be named with the shared skip note: {stderr}"
    );

    // The dump says the same thing about the same server, in the same posture.
    let (code, dump, _stderr) = s.jack(&["--dump-mcp", "--json"]);
    assert_eq!(code, Some(0));
    let parsed: serde_json::Value = serde_json::from_str(&dump).expect("dump JSON");
    let row = parsed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"].as_str() == Some("plugin_probe_probe-srv"))
        .unwrap_or_else(|| panic!("the two surfaces disagree about what exists: {dump}"));
    assert_eq!(
        row["skipped"],
        serde_json::json!(true),
        "both surfaces must mark the same server withheld: {dump}"
    );

    // TRUSTED: the same command, now attempted instead of held.
    s.trust_cwd();
    let (code, stdout, stderr) = s.jack(&["mcp", "list"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        !line(&stdout).contains("Not started"),
        "once trusted the same pin is attempted, whatever the handshake says: {stdout}"
    );
}
