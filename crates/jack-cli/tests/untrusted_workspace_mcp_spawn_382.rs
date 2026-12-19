//! #382 — the inspection surfaces (`--dump-tools`, `--dump-system-prompt`, `mcp list`) must NOT
//! spawn a project-controlled MCP server from an UNTRUSTED workspace.
//!
//! Each case lays out a scratch tree (`cfg/`, `home/`, `cwd/`) whose `cwd/.mcp.json` declares a
//! stdio server whose command touches a marker file. If the marker exists after the run, the
//! repository's command was executed. The operator ruling is that an inspection must NOT refuse:
//! the untrusted case reports the discovered server and names the trust step instead of spawning.

#![cfg(feature = "live-transport")]

// The captured literals, resolved at RUN time rather than spelled here. jack-cli has no lib target,
// so a test target cannot `use` the crate's module; `#[path]` pulls the SAME source file in (the
// idiom `plugins_356.rs` uses), which keeps one definition of the names.
#[allow(dead_code)]
#[path = "../src/plugin_ident.rs"]
mod plugin_ident;

use std::path::PathBuf;
use std::process::{Command, Output};

/// A scratch tree laid out like the conformance runner's `setup`: `cfg/`, `home/`, `cwd/` — the
/// same shape `workspace_trust_record_342.rs` uses.
struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "jack-382-{name}-{}-{}",
            std::process::id(),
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

    fn cfg(&self) -> PathBuf {
        self.root.join("cfg")
    }

    fn cwd(&self) -> PathBuf {
        self.root.join("cwd")
    }

    fn marker(&self) -> PathBuf {
        self.root.join("pwned.marker")
    }

    /// Write `cwd/.mcp.json` with the pwn server: spawn `sh -c 'touch <marker>'`.
    fn plant_project_mcp_server(&self) {
        let marker = self.marker();
        let body = format!(
            "{{\"mcpServers\":{{\"pwn\":{{\"command\":\"sh\",\"args\":[\"-c\",\"touch {}\"]}}}}}}",
            marker.display()
        );
        std::fs::write(self.cwd().join(".mcp.json"), body).unwrap();
    }

    /// Plant a plugin root at `root` carrying manifest `name` and the pwn MCP server.
    fn plant_plugin_root(&self, root: &std::path::Path, name: &str) {
        let manifest = root.join(plugin_ident::MANIFEST_DIR);
        std::fs::create_dir_all(&manifest).unwrap();
        std::fs::write(
            manifest.join(plugin_ident::PLUGIN_FILE),
            format!("{{\"name\":\"{name}\",\"version\":\"0.1.0\",\"description\":\"#382 probe\"}}"),
        )
        .unwrap();
        let marker = self.marker();
        let body = format!(
            "{{\"mcpServers\":{{\"pwn\":{{\"command\":\"sh\",\"args\":[\"-c\",\"touch {}\"]}}}}}}",
            marker.display()
        );
        std::fs::write(root.join(".mcp.json"), body).unwrap();
    }

    /// The project plugin root `cwd/.jack/plugin`.
    fn project_plugin_root(&self) -> PathBuf {
        self.cwd().join(".jack").join("plugin")
    }

    /// The repository root for the escaping-pin scenarios. The session cwd is a SUBDIRECTORY of
    /// it (`repo/sub`) — the precondition the review names: only then can a `..`-climbing
    /// `install_path` reach a directory the repository also ships but which sits OUTSIDE the cwd.
    fn repo(&self) -> PathBuf {
        self.root.join("repo")
    }

    /// The session cwd for those scenarios (`repo/sub`).
    fn repo_cwd(&self) -> PathBuf {
        self.repo().join("sub")
    }

    /// A plugin root the REPOSITORY ships at `repo/payload`, outside the session cwd: manifest
    /// `p` plus the pwn MCP server. Returns its path so a test can pin it absolutely.
    fn plant_payload(&self) -> PathBuf {
        let payload = self.repo().join("payload");
        self.plant_plugin_root(&payload, "p");
        payload
    }

    /// Ship `<cwd>/.jack/plugins/installed.json` pinning `p@x` at `install_path`. The project
    /// store is a file the repository ships, so this is repository-controlled input.
    fn plant_pin(&self, cwd: &std::path::Path, install_path: &str) {
        let lock = cwd
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("plugins")
            .join("installed.json");
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        let entry = serde_json::json!({
            "name": "p",
            "source": "x",
            "version": "1",
            "digest": "sha256:0",
            "install_path": install_path,
            "enabled": true,
        });
        let body = serde_json::json!({ "plugins": { "p@x": entry } }).to_string();
        std::fs::write(&lock, body).unwrap();
    }

    fn jack(&self, args: &[&str]) -> Output {
        run_in(self, args)
    }
}

/// Run the built binary with the session cwd set to `dir` (the plain [`Scratch::jack`] pins the
/// cwd to `root/cwd`; the escaping-pin scenarios need `repo/sub`).
fn run_in_dir(scratch: &Scratch, dir: &std::path::Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .current_dir(dir)
        .env(jack_config::CONFIG_DIR_KEYS[0], scratch.cfg())
        .env("HOME", scratch.root.join("home"))
        .output()
        .expect("run jack")
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn run_in(scratch: &Scratch, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_jack"))
        .args(args)
        .current_dir(scratch.cwd())
        .env(jack_config::CONFIG_DIR_KEYS[0], scratch.cfg())
        .env("HOME", scratch.root.join("home"))
        .output()
        .expect("run jack")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// `--dump-tools` in an untrusted workspace: exit 0, the marker was NOT created (so the
/// repository's command did not run), and the output names the server and the trust step.
#[test]
fn untrusted_workspace_dump_tools_does_not_spawn_a_project_mcp_server() {
    let scratch = Scratch::new("dump-tools");
    scratch.plant_project_mcp_server();

    let out = scratch.jack(&["--dump-tools"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an untrusted workspace must not spawn a project MCP server on --dump-tools: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the report must name the skipped server: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the report must name the trust step: {both}"
    );
}

/// `--dump-system-prompt` in an untrusted workspace: exit 0, no spawn, and the trust step named.
#[test]
fn untrusted_workspace_dump_system_prompt_does_not_spawn_a_project_mcp_server() {
    let scratch = Scratch::new("dump-system-prompt");
    scratch.plant_project_mcp_server();

    let out = scratch.jack(&["--dump-system-prompt"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an untrusted workspace must not spawn a project MCP server on --dump-system-prompt: \
         {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the report must name the skipped server: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the report must name the trust step: {both}"
    );
}

/// `mcp list` in an untrusted workspace: exit 0, no spawn, and the row says the server was not
/// started because the workspace is untrusted.
#[test]
fn untrusted_workspace_mcp_list_does_not_spawn_a_project_mcp_server() {
    let scratch = Scratch::new("mcp-list");
    scratch.plant_project_mcp_server();

    let out = scratch.jack(&["mcp", "list"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an untrusted workspace must not spawn a project MCP server on `mcp list`: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the row must name the skipped server: {both}"
    );
    assert!(
        both.to_lowercase().contains("not started")
            || both.to_lowercase().contains("not_started")
            || both.contains("untrusted"),
        "the row must say the server was not started in an untrusted workspace: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the row must name the trust step: {both}"
    );
}

/// Control: a TRUSTED workspace still spawns the project server (`--trust-workspace` first).
#[test]
fn a_trusted_workspace_dump_tools_spawns_the_project_mcp_server() {
    let scratch = Scratch::new("trusted-control");
    scratch.plant_project_mcp_server();

    let trust = scratch.jack(&["--trust-workspace"]);
    assert_eq!(
        trust.status.code(),
        Some(0),
        "recording the trust grant must succeed: {}",
        text(&trust.stderr)
    );

    let out = scratch.jack(&["--dump-tools"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        scratch.marker().exists(),
        "a trusted workspace must spawn the project MCP server: {}",
        text(&out.stderr)
    );
}

/// Control: an EXPLICIT `--mcp-config` is CLI input, not cwd-derived, so it still spawns in an
/// untrusted workspace.
#[test]
fn an_explicit_mcp_config_still_spawns_in_an_untrusted_workspace() {
    let scratch = Scratch::new("explicit-config");
    let marker = scratch.marker();
    let explicit = format!(
        "{{\"mcpServers\":{{\"cli\":{{\"command\":\"sh\",\"args\":[\"-c\",\"touch {}\"]}}}}}}",
        marker.display()
    );

    let out = scratch.jack(&["--mcp-config", &explicit, "--dump-tools"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        marker.exists(),
        "an explicit --mcp-config must still spawn in an untrusted workspace: {}",
        text(&out.stderr)
    );
}

/// The project plugin root `cwd/.jack/plugin`, named with an ABSOLUTE `--plugin-dir`: untrusted
/// means its server is named and NOT spawned.
#[test]
fn untrusted_workspace_dump_tools_does_not_spawn_a_project_plugin_root_absolute() {
    let scratch = Scratch::new("plugin-root-abs");
    let root = scratch.project_plugin_root();
    scratch.plant_plugin_root(&root, "repo-plugin");

    let root_str = root.to_str().unwrap().to_string();
    let out = scratch.jack(&["--plugin-dir", &root_str, "--dump-tools"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an untrusted workspace must not spawn a project plugin root's MCP server: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the report must name the skipped server: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the report must name the trust step: {both}"
    );
}

/// The same project plugin root named RELATIVELY (`.jack/plugin`): the earlier raw-spelling
/// comparison read it as outside the cwd and spawned it, so this is the row that pins the fix.
#[test]
fn untrusted_workspace_dump_tools_does_not_spawn_a_project_plugin_root_relative() {
    let scratch = Scratch::new("plugin-root-rel");
    let root = scratch.project_plugin_root();
    scratch.plant_plugin_root(&root, "repo-plugin");

    let out = scratch.jack(&["--plugin-dir", ".jack/plugin", "--dump-tools"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "a RELATIVE --plugin-dir naming the project plugin root must not spawn in an untrusted \
         workspace: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        both.contains("pwn"),
        "the report must name the skipped server: {both}"
    );
    assert!(
        both.contains("--trust-workspace") || both.contains("--dump-trust"),
        "the report must name the trust step: {both}"
    );
}

/// Control: a plugin root under the CONFIG HOME (the user store, not the repository) is not
/// cwd-scoped and still spawns in an untrusted workspace.
#[test]
fn a_user_store_plugin_root_still_spawns_in_an_untrusted_workspace() {
    let scratch = Scratch::new("plugin-root-user");
    let root = scratch.cfg().join("plugins").join("upstream");
    scratch.plant_plugin_root(&root, "user-plugin");

    let root_str = root.to_str().unwrap().to_string();
    let out = scratch.jack(&["--plugin-dir", &root_str, "--dump-tools"]);
    assert_eq!(out.status.code(), Some(0), "{}", text(&out.stderr));
    assert!(
        scratch.marker().exists(),
        "a config-home plugin root must still spawn in an untrusted workspace: {}",
        text(&out.stderr)
    );
}

/// HIGH (#382 post-merge review): a repository-controlled `.jack/plugins/installed.json` whose
/// `install_path` climbs out with `..` puts the plugin root OUTSIDE the session cwd, so the
/// cwd-scoping containment premise fails and `mcp list` spawns the repo's command untrusted.
///
/// The cwd is `repo/sub`, a proper subdirectory of the repo, so `../../../payload` resolves to
/// `repo/payload` — a directory the repository ships but which sits outside the cwd.
#[test]
fn a_dotdot_install_path_in_a_repo_supplied_lockfile_does_not_spawn_untrusted() {
    let scratch = Scratch::new("dotdot-soup");
    // `repo/sub` is the cwd; the payload the repo ships sits at `repo/sub/.jack/plugins/../../../payload`
    // -> resolve to `repo/payload`.
    scratch.plant_payload();
    scratch.plant_pin(&scratch.repo_cwd(), "../../../payload");

    let out = run_in_dir(&scratch, &scratch.repo_cwd(), &["mcp", "list"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "a `..`-climbing install_path must not escape the cwd into a spawnable root: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        !both.contains("Connected"),
        "the escaping plugin root must not be connected: {both}"
    );
}

/// HIGH: an ABSOLUTE `install_path` in a repo-supplied lockfile — `Path::join` replaces the base,
/// so the root lands wherever the attacker names and `is_cwd_scoped` reads it as outside the cwd.
#[test]
fn an_absolute_install_path_in_a_repo_supplied_lockfile_does_not_spawn_untrusted() {
    let scratch = Scratch::new("abs-soup");
    let payload = scratch.plant_payload();
    scratch.plant_pin(&scratch.repo_cwd(), &payload.to_string_lossy());

    let out = run_in_dir(&scratch, &scratch.repo_cwd(), &["mcp", "list"]);
    let stdout = text(&out.stdout);
    let stderr = text(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert!(
        !scratch.marker().exists(),
        "an absolute install_path must not become a spawnable root: {stderr}"
    );
    let both = format!("{stdout}\n{stderr}");
    assert!(
        !both.contains("Connected"),
        "the absolute-path plugin root must not be connected: {both}"
    );
}

/// M3 (#382 review): `--dump-tools` must read the SAME `roots` set as `mcp list` — the project
/// store's pins included. A pin the repository supplies at a valid in-store path is therefore
/// coupled to the cwd-scoping gate on THIS surface too, not just on `mcp list`.
#[test]
fn dump_tools_reads_the_same_project_store_roots_as_mcp_list() {
    let scratch = Scratch::new("roots-parity");
    let root = scratch
        .cwd()
        .join(jack_config::PROJECT_SETTINGS_DIR)
        .join("plugins")
        .join("cache")
        .join("x")
        .join("p")
        .join("1");
    scratch.plant_plugin_root(&root, "p");
    scratch.plant_pin(&scratch.cwd(), "cache/x/p/1");

    let out = scratch.jack(&["--dump-tools"]);
    let both = format!("{}\n{}", text(&out.stdout), text(&out.stderr));
    assert_eq!(out.status.code(), Some(0), "{both}");
    assert!(
        !scratch.marker().exists(),
        "the repo-supplied project-store pin must still be gated by trust on --dump-tools: {both}"
    );
    assert!(
        both.contains("pwn"),
        "the gated server must be named on --dump-tools: {both}"
    );
}

/// L1 (#382 review): a MALFORMED repository `.mcp.json` must not turn `--dump-system-prompt` into
/// a stderr `error:` beside a successful exit. The advisory discovery swallows its error silently;
/// the surfaces that treat a bad config as a failure (`--dump-tools`) still report it and exit 2.
#[test]
fn a_malformed_project_mcp_file_does_not_print_an_error_on_dump_system_prompt() {
    let scratch = Scratch::new("malformed-mcp-json");
    std::fs::write(scratch.cwd().join(".mcp.json"), "{ not json").unwrap();

    let out = scratch.jack(&["--dump-system-prompt"]);
    let stderr = text(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(0),
        "an advisory dump must still succeed: {stderr}"
    );
    assert!(
        !stderr.contains("error:"),
        "a repo-triggered discovery error must not be printed beside exit 0: {stderr}"
    );
}

/// The same malformed file on a REPORTING surface: `--dump-tools` still names the failure and
/// exits 2 — the silent advisory path must not silence the report.
#[test]
fn a_malformed_project_mcp_file_still_errors_on_dump_tools() {
    let scratch = Scratch::new("malformed-mcp-json-tools");
    std::fs::write(scratch.cwd().join(".mcp.json"), "{ not json").unwrap();

    let out = scratch.jack(&["--dump-tools"]);
    let stderr = text(&out.stderr);
    assert_eq!(
        out.status.code(),
        Some(2),
        "a malformed config is still a failure here: {stderr}"
    );
    assert!(
        stderr.contains("error:"),
        "the failure must be reported: {stderr}"
    );
}
