//! Tests for the hidden test-only surfaces (#56): `jack --dump-config <key>` and
//! `jack --dump-mcp [--json]`.
//!
//! These replay the fixtures `conformance/fixtures/config/invoke-layer-precedence.meta.json` and
//! `conformance/fixtures/mcp/invoke-discovery-project.meta.json` in-process, so a regression is
//! caught by `cargo test` before the conformance driver runs.

use std::path::{Path, PathBuf};
use std::process::Command;

/// A scratch tree laid out like the conformance runner's `setup`: `cfg/`, `home/`, `cwd/`.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-dump-{}-{}-{}",
            std::process::id(),
            name,
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(root.join("cfg")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("cwd")).unwrap();
        Self { root }
    }

    fn write(&self, rel: &str, body: &str) -> &Self {
        let path = self.root.join("cwd").join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        self
    }

    /// Create a directory (relative to the scratch root) — e.g. a skill dir or project store.
    fn mkdir(&self, rel: &str) -> &Self {
        std::fs::create_dir_all(self.root.join(rel)).unwrap();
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

fn write_settings(home: &Path, model: &str) {
    let dir = home.join("cfg");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("settings.json"),
        format!("{{\"model\":\"{model}\"}}"),
    )
    .unwrap();
}

#[test]
fn dump_config_resolves_local_over_project_over_user() {
    let s = Scratch::new("precedence");
    write_settings(&s.root, "USER");
    s.write(".jack/settings.json", r#"{"model":"PROJECT"}"#)
        .write(".jack/settings.local.json", r#"{"model":"LOCAL"}"#);

    let (code, stdout, stderr) = s.jack(&["--dump-config", "model"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert_eq!(stdout, "LOCAL\n");
}

#[test]
fn dump_config_settings_flag_outranks_every_layer() {
    let s = Scratch::new("settings-flag");
    write_settings(&s.root, "USER");
    s.write(".jack/settings.json", r#"{"model":"PROJECT"}"#)
        .write(".jack/settings.local.json", r#"{"model":"LOCAL"}"#);

    let (code, stdout, _) = s.jack(&["--dump-config", "model", "--settings", r#"{"model":"CLI"}"#]);
    assert_eq!(code, Some(0));
    assert_eq!(stdout, "CLI\n");
}

#[test]
fn dump_config_unknown_key_is_harness_error_exit_two() {
    let s = Scratch::new("unknown");
    write_settings(&s.root, "USER");
    let (code, stdout, stderr) = s.jack(&["--dump-config", "nope"]);
    assert_eq!(code, Some(2));
    assert_eq!(stdout, "");
    assert!(stderr.contains("unknown config key"), "stderr: {stderr}");
}

#[test]
fn dump_mcp_json_discovers_a_project_mcp_file() {
    let s = Scratch::new("mcp");
    s.write(
        ".mcp.json",
        r#"{"mcpServers":{"probe":{"command":"python3","args":["server.py"]}}}"#,
    );
    let (code, stdout, stderr) = s.jack(&["--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let servers = parsed.as_array().unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0]["name"], "probe");
    assert_eq!(servers[0]["command"], "python3");
    assert_eq!(servers[0]["args"][0], "server.py");
}

#[test]
fn dump_mcp_names_a_withheld_server_in_an_untrusted_workspace() {
    // #883 M1: `mcp list` refuses to spawn a cwd-scoped server in an untrusted clone and says so.
    // The dump listed the same server as though a session would start it — one question, two
    // answers. It is still LISTED (this surface never refuses, #382) but marked withheld, and the
    // same sentence names it, so neither surface can contradict the other.
    let s = Scratch::new("mcp-untrusted");
    s.write(
        ".mcp.json",
        r#"{"mcpServers":{"probe":{"command":"python3","args":["server.py"]}}}"#,
    );

    let (code, stdout, stderr) = s.jack(&["--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let servers = parsed.as_array().unwrap();
    assert_eq!(servers.len(), 1, "the server is still listed: {stdout}");
    assert_eq!(
        servers[0]["skipped"],
        serde_json::json!(true),
        "an untrusted cwd's server must be marked withheld: {stdout}"
    );
    assert!(
        stderr.contains("probe") && stderr.contains("not trusted"),
        "the withheld server must be named the way `mcp list` names it: {stderr}"
    );
}

#[test]
fn dump_mcp_marks_a_server_startable_once_the_workspace_is_trusted() {
    // The other half: trust flips the same row, so `skipped` is the gate rather than a constant.
    let s = Scratch::new("mcp-trusted");
    s.write(
        ".mcp.json",
        r#"{"mcpServers":{"probe":{"command":"python3","args":["server.py"]}}}"#,
    );
    let (code, _, _) = s.jack(&["--trust-workspace"]);
    assert_eq!(code, Some(0));

    let (code, stdout, stderr) = s.jack(&["--dump-mcp", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(
        parsed.as_array().unwrap()[0]["skipped"],
        serde_json::json!(false),
        "a trusted cwd's server is startable: {stdout}"
    );
    assert!(
        !stderr.contains("was not started"),
        "nothing is withheld once trusted: {stderr}"
    );
}

#[test]
fn dump_skills_accounts_project_and_user_layers() {
    let s = Scratch::new("skills");
    s.mkdir("cwd/.jack/skills/proj-skill");
    s.mkdir("cfg/skills/user-skill");

    let (code, stdout, stderr) = s.jack(&["--dump-skills", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["project"], serde_json::json!(["proj-skill"]));
    assert_eq!(parsed["user"], serde_json::json!(["user-skill"]));
    assert_eq!(parsed["counts"]["project"], 1);
    assert_eq!(parsed["counts"]["user"], 1);
}

#[test]
fn dump_hooks_flattens_events_with_matcher_and_command() {
    let s = Scratch::new("hooks");
    s.write(
        ".jack/settings.json",
        r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"echo hi"}]}],"SessionStart":[{"hooks":[{"type":"command","command":"echo start"}]}]}}"#,
    );

    let (code, stdout, stderr) = s.jack(&["--dump-hooks", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["PreToolUse"][0]["matcher"], "Bash");
    assert_eq!(parsed["PreToolUse"][0]["command"], "echo hi");
    assert_eq!(parsed["SessionStart"][0]["command"], "echo start");
}

#[test]
fn dump_session_resolves_slug_and_newest_transcript() {
    let s = Scratch::new("session");
    // The layout: <config-home>/projects/<cwd-with-slashes-as-dashes>/<id>.jsonl
    let cwd = s.root.join("cwd");
    let slug = cwd.to_string_lossy().replace('/', "-");
    let store = s.root.join("cfg").join("projects").join(&slug);
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(
        store.join("11111111-1111-1111-1111-111111111111.jsonl"),
        "{}\n",
    )
    .unwrap();

    let (code, stdout, stderr) = s.jack(&["--dump-session", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(parsed["session_id"], "11111111-1111-1111-1111-111111111111");
    assert_eq!(parsed["project_slug"], slug);
    assert!(parsed["transcript_path"]
        .as_str()
        .unwrap()
        .ends_with("11111111-1111-1111-1111-111111111111.jsonl"));
    assert_eq!(parsed["cwd"], cwd.to_string_lossy().as_ref());
}

#[test]
fn dump_tools_reports_the_launchers_the_turn_advertises() {
    // #216: `--dump-tools` built its own list from `jack_tools::default_set()` and so omitted the
    // two cli-level launchers the live turn appends afterwards — `SendMessage` (#104) and `Agent`
    // (#181). The command that exists to report the model's surface misreported it (13 vs 15).
    // The dump path and the turn now share one builder, and this test fails if they ever diverge
    // again: it asserts the SHIPPED binary's surface, not the builder in isolation.
    let s = Scratch::new("tools");
    let (code, stdout, stderr) = s.jack(&["--dump-tools", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let parsed: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let names: Vec<&str> = parsed
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    // Non-vacuous: an empty surface must not pass the presence checks below by default.
    assert!(!names.is_empty(), "surface was empty");
    assert!(
        names.contains(&"Agent"),
        "`Agent` (#181) missing from --dump-tools: {names:?}"
    );
    assert!(
        names.contains(&"SendMessage"),
        "`SendMessage` (#104) missing from --dump-tools: {names:?}"
    );
    // #534: `SendMessage`'s captured description tells the model to use `ListPeers`; the report
    // must carry the discovery tool, or the surface it describes names an unreachable tool.
    assert!(
        names.contains(&"ListPeers"),
        "`ListPeers` (#534) missing from --dump-tools: {names:?}"
    );
    // §7 (#305): the report must advertise the loader, or the surface it reports offers no way
    // to reach the tools it defers (`find_tools`, registered by `deferred::arm`).
    assert!(
        names.contains(&"find_tools"),
        "`find_tools` (#305) missing from --dump-tools: {names:?}"
    );
}

#[test]
fn dump_system_prompt_appends_through_the_assembler() {
    // #230 residual: `--append-system-prompt` was folded in `main` into a flat
    // `JACK_SYSTEM_PROMPT + append` string, which never reached the assembler — so the appended
    // session lost every conditional section (`# Environment` among them). The append now rides
    // through `session_facts::compose` and is applied AFTER assembly. Asserted at the SHIPPED
    // binary's `--dump-system-prompt` wire seam, the same composition the live turn sends.
    let s = Scratch::new("append-system-prompt");
    let (code, stdout, stderr) = s.jack(&[
        "--dump-system-prompt",
        "--model",
        "jack-test",
        "--append-system-prompt",
        "APPEND-MARKER",
    ]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    // The append did NOT replace the assembled prompt: the conditional section survives.
    assert!(
        stdout.contains("# Environment"),
        "appending dropped the assembled `# Environment` section:\n{stdout}"
    );
    assert!(
        stdout.contains("APPEND-MARKER"),
        "the appended text is missing:\n{stdout}"
    );
    // ...and the append lands AFTER the assembled body, not instead of it.
    let env_at = stdout.find("# Environment").unwrap();
    let marker_at = stdout.find("APPEND-MARKER").unwrap();
    assert!(
        marker_at > env_at,
        "the append must follow the assembled body:\n{stdout}"
    );
}

#[test]
fn dump_system_prompt_replace_replaces_rather_than_appends() {
    // #155 S1: `--system-prompt` REPLACES the prompt, so the assembled body (and its `# Environment`
    // section) is deliberately absent. This is the contrast that keeps the append fix honest — the
    // two flags must NOT behave the same — pinned at the shipped wire seam.
    let s = Scratch::new("replace-system-prompt");
    let (code, stdout, stderr) = s.jack(&[
        "--dump-system-prompt",
        "--model",
        "jack-test",
        "--system-prompt",
        "REPLACE-ONLY-BODY",
    ]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("REPLACE-ONLY-BODY"),
        "the replace text is missing:\n{stdout}"
    );
    assert!(
        !stdout.contains("# Environment"),
        "`--system-prompt` REPLACES the prompt; the assembled section must be gone:\n{stdout}"
    );
}

#[test]
fn dump_system_prompt_carries_the_environment_section_to_the_lead() {
    // #230 P-13 (lead half): `# Environment` must reach the **lead** model, not just the sub-agent
    // trailer (`spawned_child_prompt_carries_the_leads_environment_trailer` pins the child seam).
    // `--dump-system-prompt` composes through the SAME `session_facts::compose` the live turn and
    // the TUI use, so this asserts the shipped binary's lead surface — the wire-level evidence the
    // register flagged as execution-only. A regression that drops the section here is a red test.
    let s = Scratch::new("system-prompt");
    let (code, stdout, stderr) = s.jack(&["--dump-system-prompt", "--model", "jack-test"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("# Environment"),
        "the lead's system prompt is missing the `# Environment` section:\n{stdout}"
    );
    assert!(
        stdout.contains(" - Primary working directory: "),
        "the `# Environment` section is missing the working-directory line:\n{stdout}"
    );
    assert!(
        stdout.contains(" - You are powered by the model named jack-test."),
        "the `# Environment` section is missing the model-identity line:\n{stdout}"
    );
}

#[test]
fn dump_system_prompt_carries_every_spec_section_in_order() {
    // #230 acceptance row: "`jack --dump-system-prompt` shows every section in the spec's order".
    // The unit-level golden test pins the `SPEC_*` constants against the document, but only the
    // SHIPPED binary proves the *assembled* body still carries them, in order, at the same
    // `session_facts::compose` seam the live turn and the TUI send. Each heading is asserted
    // separately (a dropped section names itself), then the order is asserted as a whole.
    let s = Scratch::new("section-order");
    let (code, stdout, stderr) = s.jack(&["--dump-system-prompt", "--model", "jack-test"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    // P-05 → P-13, the lead's sections in `docs/HARNESS_AGENT_PROMPTS.md` assembly order; P-11 and
    // P-13 are the dynamic tail, so this also asserts the boundary is between P-10 and P-11.
    let headings = [
        "# System",
        "# Doing tasks",
        "# Executing actions with care",
        "# Using your tools",
        "# Tone and style",
        "# Output efficiency",
        "# Session-specific guidance",
        "# Environment",
    ];
    let mut last = 0;
    for heading in headings {
        let at = stdout.find(heading).unwrap_or_else(|| {
            panic!("the lead's system prompt is missing the `{heading}` section:\n{stdout}")
        });
        assert!(
            at >= last,
            "`{heading}` is out of spec order in the assembled prompt:\n{stdout}"
        );
        last = at;
    }
}

#[test]
fn dump_system_prompt_states_where_this_sessions_own_transcript_is() {
    // #168: asked to read its own history, Jack grepped the ledger (token METRICS, so a project-name
    // grep reads 0 there), then wandered into a sibling tool's private store under the home
    // directory, and only then found the real file with a broad `find`. ~2 minutes.
    //
    // The answer is derivable from the session id and the cwd, so the prompt now STATES it: the id
    // and the absolute transcript path, resolved through the store's own `project_dir` +
    // `transcript_path`, which is exactly where the session writes. A dump has no plan, so the id
    // comes from `latest_session_id` — the same newest-transcript rule `--dump-session` uses.
    //
    // This fails without the section (nothing else in the prompt carries a `.jsonl` path), which is
    // the regression it pins.
    let s = Scratch::new("self-transcript");
    // Learn the SLUG from the product rather than deriving it here: `context()` reads the cwd with
    // `getcwd()`, which resolves symlinks, so a slug slugged from the raw temp path (on macOS
    // `/var` -> `/private/var`) would build the project dir the child never looks in.
    let (code, out, stderr) = s.jack(&["--dump-session", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let slug: String = serde_json::from_str::<serde_json::Value>(&out)
        .expect("dump-session is JSON")["project_slug"]
        .as_str()
        .expect("a slug is always reported")
        .to_string();
    let id = "11111111-2222-3333-4444-555555555555";
    let project = s.root.join("cfg").join("projects").join(&slug);
    std::fs::create_dir_all(&project).unwrap();
    std::fs::write(
        project.join(format!("{id}.jsonl")),
        "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
    )
    .unwrap();
    // And the PATH from the product too: `--dump-session` resolves this same newest-transcript rule,
    // so the assertion is against the store's own answer, not a path this test rebuilt.
    let (code, out, stderr) = s.jack(&["--dump-session", "--json"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    let resolved = serde_json::from_str::<serde_json::Value>(&out).expect("dump-session is JSON");
    let path = resolved["transcript_path"]
        .as_str()
        .expect("the transcript now exists")
        .to_string();

    let (code, stdout, stderr) = s.jack(&["--dump-system-prompt", "--model", "jack-test"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("# Your Own Transcript"),
        "the prompt does not say where this session's own transcript is:\n{stdout}"
    );
    assert!(
        stdout.contains(id),
        "the section does not name this session's own id:\n{stdout}"
    );
    // The REAL store: `<config-home>/projects/<slug>/<id>.jsonl` — not the ledger, not the sibling
    // tool's tree.
    assert!(
        stdout.contains(&format!("`{path}`")),
        "the section does not state the real transcript path `{path}`:\n{stdout}"
    );
    assert!(
        path.contains(&format!("/projects/{slug}/")) && path.ends_with(&format!("{id}.jsonl")),
        "the resolved path is not the session store's own layout: {path}"
    );
    let section_at = stdout.find("# Your Own Transcript").unwrap();
    let section = &stdout[section_at..];
    // Boundary, stated in the section itself rather than left to be discovered: the money path for
    // "read your own history" must not be one of the two wrong ones.
    assert!(
        section.contains("holds token-accounting metrics"),
        "the ledger boundary (metrics, not conversation) is not stated:\n{section}"
    );
    assert!(
        section.contains("belongs to another agent application"),
        "the sibling store boundary (a different application's tree) is not stated:\n{section}"
    );
}

#[test]
fn dump_system_prompt_emits_a_configured_knowledge_cutoff() {
    // #248: `build_facts` set the cutoff fact empty unconditionally, so the renderer's
    // `Your knowledge cutoff is …` sentence (`prompt::environment`) was unreachable from the
    // shipped binary — no production path ever populated it. A configured model→cutoff map now
    // supplies it, looked up by the resolved model id. This asserts the real `--dump-system-prompt`
    // (the same `compose` a live turn sends) carries the sentence: the branch is reachable, not
    // dead. A model the map does not name still leaves it absent (the honest unknown).
    let s = Scratch::new("cutoff");
    std::fs::write(
        s.root.join("cfg").join("settings.json"),
        r#"{"knowledge_cutoffs":{"jack-test":"2026-01"}}"#,
    )
    .unwrap();
    let (code, stdout, stderr) = s.jack(&["--dump-system-prompt", "--model", "jack-test"]);
    assert_eq!(code, Some(0), "stderr: {stderr}");
    assert!(
        stdout.contains("Your knowledge cutoff is 2026-01."),
        "the `# Environment` section is missing the configured cutoff sentence:\n{stdout}"
    );
}
