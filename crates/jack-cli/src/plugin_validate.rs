//! `jack plugin validate <dir>` (#301): the pre-flight a plugin root is checked against before
//! anyone is told it is finished.
//!
//! **Reads only, except for one thing**: a hook script is RUN with a sample event on stdin, so a
//! hook that hangs, crashes, or answers outside the budget is caught before a session meets it. It
//! is the same budget the product gives a real hook.
//!
//! Every finding is one line, `check: detail`, and the run exits non-zero when any finding stands —
//! so "validate is green" is a claim a shell can test rather than a mood in a transcript.
//!
//! Six checks, chosen because each one has already cost a real plugin:
//!
//! * `manifest` — the manifest directory's `plugin.json` exists, is JSON, and names the plugin;
//! * `hooks` — every plugin-root file a hook command references exists, and the command runs
//!   through the shell (as the runtime runs it) and answers a sample payload of its own event inside
//!   [`HOOK_BUDGET`] with `0` (carry on) or `2` (deny). The program name of a command is NOT treated
//!   as a plugin file: `cat "${JACK_PLUGIN_ROOT}/x.md"` names a program, not a path in the root;
//! * `secrets` — no credential is pasted into the payload's own files;
//! * `mcp` — every server's command resolves, and a plugin that declares servers also declares its
//!   `scope`, because the default is user-wide and a project-only server fires in every tree;
//! * `frontmatter` — every `SKILL.md` and `*.md` under `agents/` opens with `name`/`description`;
//! * `components` — the root carries at least one thing a session loads.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::plugin_ident::{MANIFEST_DIR, MCP_FILE, PLUGIN_FILE};

/// How long one hook may take. Matches the product's own ceiling for a `command` hook, so a script
/// that passes here does not come back and hang a session.
pub const HOOK_BUDGET: Duration = Duration::from_secs(10);

/// Credential shapes worth refusing outright. Deliberately short and prefix-based: a false positive
/// costs one line of review, and a false negative ships a key.
const SECRET_MARKERS: &[&str] = &[
    "sk-ant-",
    "sk-proj-",
    "AKIA",
    "ghp_",
    "gho_",
    "xoxb-",
    "-----BEGIN ",
];

/// What one root produced. Findings are rendered in check order, so the same defect reads at the
/// same place on every run.
#[derive(Debug, Default)]
pub struct Validation {
    /// `check: detail`, one per defect.
    pub findings: Vec<String>,
}

impl Validation {
    /// Whether the root passed every check.
    #[must_use]
    pub fn ok(&self) -> bool {
        self.findings.is_empty()
    }

    /// One line per finding.
    #[must_use]
    pub fn render(&self) -> String {
        self.findings.join("\n")
    }
}

/// Check the plugin root at `root`.
#[must_use]
pub fn validate(root: &Path) -> Validation {
    let mut out = Validation::default();
    let manifest = check_manifest(root, &mut out);
    check_hooks(root, &mut out);
    check_secrets(root, &mut out);
    check_mcp(root, manifest.as_ref(), &mut out);
    check_frontmatter(root, &mut out);
    check_components(root, &mut out);
    out
}

/// The manifest must exist and parse. Returns the document when it does, so the scope check reads
/// one parse rather than a second one.
fn check_manifest(root: &Path, out: &mut Validation) -> Option<serde_json::Value> {
    let path = root.join(MANIFEST_DIR).join(PLUGIN_FILE);
    match crate::plugin_interop::read_manifest(root) {
        Ok(manifest) if !manifest.name.trim().is_empty() => {}
        Ok(_) => out
            .findings
            .push(format!("manifest: {} names nothing", path.display())),
        Err(err) => {
            out.findings.push(format!("manifest: {err}"));
            return None;
        }
    }
    // The parse above is the product's own reader (the one `install` uses), so a root that fails
    // here fails the same way at install time. The raw document is read again only for `scope`,
    // which the reader does not model.
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|body| serde_json::from_str(&body).ok())
}

/// Every hook command's plugin-root references exist, and the command answers a sample event in
/// budget.
///
/// **The program name is not a plugin file.** A real hook is `cat "${JACK_PLUGIN_ROOT}/x.md"`,
/// `sh $JACK_PLUGIN_ROOT/hooks/run.sh`, or a bare script; treating the first token of such a
/// command as a root-relative path flagged every interpreter (`cat`, `sh`, `node`) as "not a file
/// in the plugin". Instead the command is expanded through the SAME reader the runtime uses
/// ([`jack_core::hooks::expand_plugin_root_with_paths`]), and only the files those `${…}`/`$…`
/// references actually name are checked. A reference to the root directory itself (`cd $ROOT`) is
/// allowed — it exists; only a path that is genuinely absent is a defect.
fn check_hooks(root: &Path, out: &mut Validation) {
    let root_text = root.to_string_lossy();
    for (event, command) in hook_commands(root) {
        if command.split_whitespace().next().is_none() {
            out.findings
                .push(format!("hooks: `{event}` carries an empty command"));
            continue;
        }
        let (expanded, probes) =
            jack_core::hooks::expand_plugin_root_with_paths(&command, &root_text);
        // The **command word** is what the shell invokes directly, and it is the only place the
        // exec bit matters. When that word is itself a reference (`$ROOT/hooks/run.sh`) the shell
        // exec's the file and a non-`+x` script fails with 126 at run time; when the word is an
        // interpreter (`sh $ROOT/run.sh`, `cat "…"`) the script is read, not exec'd, and its mode
        // is irrelevant. The word is the first token, so when it carries an expansion the probe
        // for it is the first one collected.
        let word_is_reference = command
            .split_whitespace()
            .next()
            .is_some_and(|word| word.contains('$'));
        let command_word = word_is_reference.then(|| probes.first()).flatten();
        let mut missing = false;
        for path in &probes {
            // `exists`, not `is_file`: a command may address the root DIRECTORY (`cd $ROOT`), and a
            // directory that is present is not a missing file. Only what is truly absent is flagged.
            if !path.exists() {
                let shown = path.strip_prefix(root).unwrap_or(path.as_path());
                out.findings.push(format!(
                    "hooks: `{event}` references `{}`, which is not a file in the plugin",
                    shown.display()
                ));
                missing = true;
            }
        }
        if missing {
            continue;
        }
        #[cfg(unix)]
        if let Some(path) = command_word {
            use std::os::unix::fs::PermissionsExt;
            let executable =
                std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0);
            if !executable {
                let shown = path.strip_prefix(root).unwrap_or(path.as_path());
                out.findings.push(format!(
                    "hooks: `{event}` runs `{}` directly, which is not executable (chmod +x it, or \
                     the session cannot run it)",
                    shown.display()
                ));
                continue;
            }
        }
        run_hook(root, &event, &expanded, out);
    }
}

/// Fire one hook command with a sample payload of its own event and judge the answer.
///
/// Mirrors the runtime: a `command` hook is a **shell string**, run through `/bin/sh -c` with the
/// root exported under every [`PLUGIN_ROOT_ENVS`] name (so a script that reads the variable itself
/// sees it, whichever spelling it used) and the payload on stdin. Running the whole command — not a
/// single resolved path — is what lets a `cat "${JACK_PLUGIN_ROOT}/x.md"` hook be judged correctly
/// instead of being mistaken for a plugin-relative executable.
fn run_hook(root: &Path, event: &str, command: &str, out: &mut Validation) {
    let payload = serde_json::to_vec(&sample_payload(event)).unwrap_or_else(|_| b"{}".to_vec());
    let mut spawn = Command::new("/bin/sh");
    spawn
        .arg("-c")
        .arg(command)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // EXPORTED under each name the runtime expands, so the sample run sees what a real fire sees.
    for name in jack_core::hooks::PLUGIN_ROOT_ENVS {
        spawn.env(name, root);
    }
    let spawn = spawn.spawn();
    let mut child = match spawn {
        Ok(child) => child,
        Err(err) => {
            out.findings
                .push(format!("hooks: `{event}` could not start: {err}"));
            return;
        }
    };
    if let Some(mut stdin) = child.stdin.take() {
        use std::io::Write;
        let _ = stdin.write_all(&payload);
    }
    let deadline = Instant::now() + HOOK_BUDGET;
    let code = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code(),
            Ok(None) if Instant::now() > deadline => {
                let _ = child.kill();
                let _ = child.wait();
                out.findings.push(format!(
                    "hooks: `{event}` did not answer inside {}s",
                    HOOK_BUDGET.as_secs()
                ));
                return;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(25)),
            Err(err) => {
                out.findings
                    .push(format!("hooks: `{event}` could not be waited on: {err}"));
                return;
            }
        }
    };
    // 0 is "carry on" and 2 is the deny convention; anything else is a crash a session would meet.
    match code {
        Some(0) | Some(2) => {}
        other => out.findings.push(format!(
            "hooks: `{event}` exited {} on a sample event (0 or 2 expected)",
            other.map_or_else(|| "by signal".to_string(), |c| c.to_string())
        )),
    }
}

/// A stand-in payload for one event, compact but field-complete enough that a strict script parses
/// it. `hook_event_name` is the real one so a script switching on it takes its own branch.
fn sample_payload(event: &str) -> serde_json::Value {
    let mut doc = serde_json::json!({
        "session_id": "validate",
        "hook_event_name": event,
        "cwd": ".",
    });
    if let serde_json::Value::Object(map) = &mut doc {
        match event {
            "PreToolUse" | "PostToolUse" => {
                map.insert("tool_name".into(), "Bash".into());
                map.insert(
                    "tool_input".into(),
                    serde_json::json!({ "command": "echo validate" }),
                );
                map.insert("tool_use_id".into(), "validate".into());
            }
            "UserPromptSubmit" => {
                map.insert("prompt".into(), "validate".into());
            }
            "Notification" => {
                map.insert("message".into(), "validate".into());
                map.insert("title".into(), "validate".into());
            }
            _ => {}
        }
    }
    doc
}

/// `hooks/hooks.json` as `(event, command)` pairs. Both shapes a hand-written file uses are read —
/// a command under a matcher's `hooks`, or directly under the event — because a check that skips
/// half the file reports a green it did not measure.
fn hook_commands(root: &Path) -> Vec<(String, String)> {
    let path = root.join("hooks").join("hooks.json");
    let Ok(body) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let Ok(doc) = serde_json::from_str::<serde_json::Value>(&body) else {
        return Vec::new();
    };
    let Some(hooks) = doc.get("hooks").and_then(serde_json::Value::as_object) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (event, value) in hooks {
        collect_commands(event, value, &mut out);
    }
    out
}

/// Walk one event's value for `command` strings.
fn collect_commands(event: &str, value: &serde_json::Value, out: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::String(command) => out.push((event.to_string(), command.clone())),
        serde_json::Value::Array(items) => {
            for item in items {
                collect_commands(event, item, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                // Only `command`/`cmd` seed a run: a `matcher` or a `"type": "command"` is not one.
                if matches!(key.as_str(), "command" | "cmd") {
                    if let Some(command) = child.as_str() {
                        out.push((event.to_string(), command.to_string()));
                        continue;
                    }
                }
                if !child.is_string() {
                    collect_commands(event, child, out);
                }
            }
        }
        _ => {}
    }
}

/// No credential pasted into the plugin's own files.
fn check_secrets(root: &Path, out: &mut Validation) {
    for rel in tracked_files(root) {
        let path = root.join(&rel);
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (index, line) in body.lines().enumerate() {
            // A line that hands the value to an environment lookup is a reference, not a copy; the
            // marker on such a line names the variable and is what the plugin is SUPPOSED to do.
            if line.contains("${") || line.contains("$JACK_") || line.contains("env.") {
                continue;
            }
            for marker in SECRET_MARKERS {
                if line.contains(marker) {
                    out.findings.push(format!(
                        "secrets: {}:{} looks like a credential ({marker}) — reference it from the \
                         environment instead",
                        rel.display(),
                        index + 1
                    ));
                    break;
                }
            }
        }
    }
}

/// Every MCP server's command resolves, and a server-bearing plugin declares its scope.
fn check_mcp(root: &Path, manifest: Option<&serde_json::Value>, out: &mut Validation) {
    // Read through the merged leaf so a plugin that declares its servers in
    // the manifest `plugin.json` under `mcpServers` (the portable format) is validated exactly like one
    // that uses `.mcp.json` — same scope check, same command resolution, no drift.
    let Some(declared) = crate::plugin_cmd::read_mcp_servers(root) else {
        return;
    };
    // A refused `mcpServers` path means the manifest contributed nothing. It only reached stderr
    // before, so `read_mcp_servers` returned `None` and this function returned early, reporting
    // VALID on exactly the case the confinement check exists for.
    //
    // The "registers no server" tail is only true when NOTHING else contributes: the merge with
    // `.mcp.json` is unconditional, so a root whose `.mcp.json` still declares servers registers
    // them fine and a blanket tail would overstate the refusal.
    let registers_nothing = declared.servers.is_empty() && declared.skipped.is_empty();
    for why in &declared.refused {
        out.findings.push(if registers_nothing {
            format!("mcp: {why} — the plugin registers no server")
        } else {
            format!("mcp: {why}")
        });
    }
    // A server dropped for a `${user_config.*}` placeholder is VALID but will not register, so the
    // report must say so instead of staying quiet about a plugin that silently loses a server.
    for (name, _var) in &declared.skipped {
        out.findings.push(format!(
            "mcp: server `{name}` references `${{user_config.*}}`, which Jack does not resolve — \
             the server is declared but will not register"
        ));
    }
    let served = declared.servers;
    if served.is_empty() {
        return;
    }
    // Name the FILE a server actually came from: with two possible declarations, "declares 2
    // server(s)" alone does not tell the author where to add the scope.
    let where_from = declared.sources.join(" and ");
    let scope = manifest
        .and_then(|doc| doc.get("scope"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim);
    match scope {
        None => out.findings.push(format!(
            "mcp: {where_from} declares {} server(s) but the manifest declares no `scope` — the \
             default is user-wide, so a server that only serves one project would fire in every tree",
            served.len()
        )),
        Some(other) if !matches!(other, "project" | "user") => out.findings.push(format!(
            "mcp: manifest `scope` is `{other}`; expected `project` or `user`"
        )),
        Some(_) => {}
    }
    for (name, config) in served {
        // `url`-only entries are remote and have no command to resolve.
        let Some(command) = config.get("command").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(binary) = first_word(command) else {
            out.findings
                .push(format!("mcp: server `{name}` declares an empty command"));
            continue;
        };
        if let Some(problem) = unresolvable(root, binary, &config) {
            out.findings.push(format!("mcp: server `{name}` {problem}"));
        }
    }
}

/// The command word of a `command` string, with a quoted first argument kept whole.
///
/// `split_whitespace` is wrong for the shapes a real server uses. `"$JACK_PLUGIN_ROOT/my server"`
/// names one file but splits into `"$JACK_PLUGIN_ROOT/my`, which is then reported missing. Quotes
/// are honoured here for the same reason a shell honours them: the word only ends at an unquoted
/// space. Nothing is unescaped — the caller resolves the text as written, and a quote character is
/// a delimiter, not part of the name.
fn first_word(command: &str) -> Option<&str> {
    let mut quote: Option<char> = None;
    for (i, ch) in command.char_indices() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                // A leading quote: the word starts AFTER it, so the delimiter never leaks into the
                // returned path.
                if command[..i].trim().is_empty() {
                    return word_after(command, i + ch.len_utf8(), ch);
                }
            }
            None if ch.is_whitespace() => {
                let word = command[..i].trim();
                if !word.is_empty() {
                    return Some(word);
                }
            }
            None => {}
        }
    }
    let word = command.trim();
    (!word.is_empty()).then_some(word)
}

/// The unquoted remainder of a word that begins with `open` at `start`, up to the matching close.
///
/// Returns the inside of the quotes only when the close is found; an unbalanced quote yields the
/// rest of the command, which is what a shell would do too.
fn word_after(command: &str, start: usize, open: char) -> Option<&str> {
    let rest = &command[start..];
    let end = rest.find(open).unwrap_or(rest.len());
    let word = &rest[..end];
    (!word.is_empty()).then_some(word)
}

/// Why `binary` cannot be started from here, or `None` when it can.
///
/// A `${JACK_PLUGIN_ROOT}/…` command is resolved INSIDE the root, exactly as a hook command is: a
/// plugin that ships its own server names it that way, and resolving it against the caller's CWD
/// would refuse every correct plugin.
///
/// `ssh` is special-cased: its first argument is a host, and an alias that exists only in the
/// operator's ssh config is resolvable by `ssh -G` long before any network is involved. That is the
/// shape a remote server most often takes, and `command -v ssh` alone says nothing about the host.
fn unresolvable(root: &Path, binary: &str, config: &serde_json::Value) -> Option<String> {
    let in_root = binary
        .strip_prefix("$JACK_PLUGIN_ROOT/")
        .or_else(|| binary.strip_prefix("./"));
    if let Some(rel) = in_root {
        return if root.join(rel).is_file() {
            None
        } else {
            Some(format!("names `{rel}`, which is not a file in the plugin"))
        };
    }
    if binary == "ssh" {
        let host = config
            .get("args")
            .and_then(serde_json::Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(serde_json::Value::as_str)
            .find(|arg| !arg.starts_with('-'))?;
        let resolved = Command::new("ssh")
            .args(["-G", host])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return match resolved {
            Ok(status) if status.success() => None,
            Ok(_) => Some(format!("names ssh host `{host}`, which does not resolve")),
            Err(_) => Some("runs `ssh`, which is not on PATH".to_string()),
        };
    }
    if binary.contains('/') {
        return if Path::new(binary).is_file() {
            None
        } else {
            Some(format!("names `{binary}`, which is not a file"))
        };
    }
    match on_path(binary) {
        true => None,
        false => Some(format!("runs `{binary}`, which is not on PATH")),
    }
}

/// Is `binary` on `PATH`? A manual walk rather than a `which` subprocess, so a host without `which`
/// still answers.
fn on_path(binary: &str) -> bool {
    let Ok(path) = std::env::var("PATH") else {
        return false;
    };
    path.split(':').any(|dir| {
        let candidate = Path::new(dir).join(binary);
        candidate.is_file()
    })
}

/// Every `skills/*/SKILL.md` and `agents/*.md` opens with `name` and `description` frontmatter.
fn check_frontmatter(root: &Path, out: &mut Validation) {
    let mut files: Vec<PathBuf> = Vec::new();
    for (_, path) in read_dir_sorted(&root.join("skills")) {
        if path.join("SKILL.md").is_file() {
            files.push(path.join("SKILL.md"));
        }
    }
    for (name, path) in read_dir_sorted(&root.join("agents")) {
        if name.ends_with(".md") && path.is_file() {
            files.push(path);
        }
    }
    for path in files {
        let Ok(body) = std::fs::read_to_string(&path) else {
            continue;
        };
        let shown = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .display()
            .to_string();
        if !body.starts_with("---\n") {
            out.findings.push(format!(
                "frontmatter: {shown} does not open with a `---` block"
            ));
            continue;
        }
        let block = body
            .split_once("---\n")
            .map(|(_, rest)| rest)
            .unwrap_or_default();
        let block = block.split("\n---").next().unwrap_or_default();
        for key in ["name:", "description:"] {
            if !block.lines().any(|line| line.starts_with(key)) {
                out.findings
                    .push(format!("frontmatter: {shown} declares no `{key}`"));
            }
        }
    }
}

/// At least one thing a session would load.
fn check_components(root: &Path, out: &mut Validation) {
    let markers = [
        root.join("skills"),
        root.join("agents"),
        root.join("commands"),
        root.join("hooks").join("hooks.json"),
        root.join(MCP_FILE),
    ];
    if !markers.iter().any(|marker| marker.exists()) {
        out.findings.push(
            "components: the root carries nothing a session loads (no skills, agents, commands, \
             hooks or MCP servers)"
                .to_string(),
        );
    }
}

/// `(name, path)` pairs under `dir`, sorted, ignoring an unreadable directory.
fn read_dir_sorted(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .map(|entry| {
            (
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Root-relative paths of every file the secret scan reads: the manifest directory, `hooks/`,
/// `skills/`, `agents/`, `commands/` and `.mcp.json`. `target/` and friends are out of the walk
/// because only these six places are payload.
fn tracked_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut dirs = vec![
        root.join(MANIFEST_DIR),
        root.join("hooks"),
        root.join("skills"),
        root.join("agents"),
        root.join("commands"),
    ];
    while let Some(dir) = dirs.pop() {
        for (_, path) in read_dir_sorted(&dir) {
            if path.is_dir() {
                dirs.push(path);
            } else if path.is_file() {
                out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            }
        }
    }
    if root.join(MCP_FILE).is_file() {
        out.push(PathBuf::from(MCP_FILE));
    }
    out.sort();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch root, removed by hand at the end of each test.
    fn root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("jack-val-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn manifest(dir: &Path, body: &str) {
        let path = dir.join(MANIFEST_DIR);
        std::fs::create_dir_all(&path).expect("manifest dir");
        std::fs::write(path.join(PLUGIN_FILE), body).expect("manifest");
    }

    /// The happy path, and the negative control that the checks are not vacuous: the same root
    /// without its manifest is refused.
    #[test]
    fn a_well_formed_root_passes_and_the_same_root_without_a_manifest_does_not() {
        let dir = root("happy");
        manifest(
            &dir,
            r#"{"name": "demo", "version": "1.0.0", "description": "d", "scope": "project"}"#,
        );
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("a.md"),
            "---\nname: a\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        assert!(validate(&dir).ok(), "{}", validate(&dir).render());
        std::fs::remove_file(dir.join(MANIFEST_DIR).join(PLUGIN_FILE)).unwrap();
        assert!(!validate(&dir).ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// #873 F1: a REFUSED `mcpServers` path must be a FINDING, so validation FAILS.
    ///
    /// The refusal only reached stderr before, and `read_mcp_servers` then returned `None`, so
    /// `check_mcp` took its let-else early return and reported the plugin VALID — on exactly the
    /// case the confinement check exists for, from the command whose job is to report it.
    #[test]
    fn a_refused_mcp_servers_path_fails_validation() {
        let dir = root("refused-path");
        let clean =
            r#"{"name": "demo", "version": "1.0.0", "description": "d", "scope": "project"}"#;
        manifest(&dir, clean);
        std::fs::create_dir_all(dir.join("agents")).unwrap();
        std::fs::write(
            dir.join("agents").join("a.md"),
            "---\nname: a\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        // The control: this root passes as it stands, so the failure below is about the path.
        assert!(validate(&dir).ok(), "{}", validate(&dir).render());

        manifest(
            &dir,
            r#"{"name": "demo", "version": "1.0.0", "description": "d", "scope": "project", "mcpServers": "/etc/servers.json"}"#,
        );
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("mcp:") && f.contains("/etc/servers.json")),
            "the refusal must be a finding naming the path: {}",
            report.render()
        );
        assert!(
            !report.ok(),
            "a refused `mcpServers` path must FAIL validation: {}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server-bearing plugin with no `scope` is refused: user-wide is the default and the case
    /// that fires a project-only server in every tree.
    #[test]
    fn a_server_bearing_root_without_a_scope_is_refused() {
        let dir = root("scope");
        manifest(&dir, r#"{"name": "demo"}"#);
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"p":{"command":"sh","args":["-c","true"]}}}"#,
        )
        .unwrap();
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("mcp:") && f.contains("no `scope`")),
            "{}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An unresolvable command is named, and a resolvable one is not.
    #[test]
    fn an_unresolvable_server_command_is_named() {
        let dir = root("unresolvable");
        manifest(&dir, r#"{"name": "demo", "scope": "project"}"#);
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"gone":{"command":"no-such-binary-301"}}}"#,
        )
        .unwrap();
        assert!(validate(&dir)
            .findings
            .iter()
            .any(|f| f.contains("no-such-binary-301")));
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"sh":{"command":"sh"}}}"#,
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.starts_with("mcp:")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A pasted key is refused; the same marker behind an environment lookup is not.
    #[test]
    fn a_pasted_credential_is_refused_and_an_environment_reference_is_not() {
        let dir = root("secrets");
        manifest(&dir, r#"{"name": "demo"}"#);
        let key = dir.join("hooks");
        std::fs::create_dir_all(&key).unwrap();
        std::fs::write(key.join("authed.json"), r#"{"token": "sk-ant-abc123"}"#).unwrap();
        assert!(validate(&dir)
            .findings
            .iter()
            .any(|f| f.contains("secrets:")));
        std::fs::write(
            key.join("authed.json"),
            r#"{"token": "${JACK_PLUGIN_TOKEN}"}"#,
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.contains("secrets:")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Frontmatter is required on both kinds, and the finding names the file's own key.
    #[test]
    fn a_skill_without_frontmatter_is_refused() {
        let dir = root("frontmatter");
        manifest(&dir, r#"{"name": "demo"}"#);
        let skill = dir.join("skills").join("s");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(skill.join("SKILL.md"), "no frontmatter here\n").unwrap();
        let report = validate(&dir);
        assert!(report.findings.iter().any(|f| f.contains("SKILL.md")));
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: s\ndescription: d\n---\nbody\n",
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.starts_with("frontmatter:")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The command word ends at an unquoted space, so a quoted path stays one word.
    ///
    /// This is the shape a real server uses when its own path carries a space; splitting on
    /// whitespace instead yields `$ROOT/my` and reports a file that is not missing.
    #[test]
    fn a_quoted_command_word_survives_an_embedded_space() {
        assert_eq!(
            first_word(r#""$JACK_PLUGIN_ROOT/my server/x""#),
            Some("$JACK_PLUGIN_ROOT/my server/x")
        );
        assert_eq!(first_word("sh"), Some("sh"));
        assert_eq!(first_word("  sh  -c true"), Some("sh"));
        assert_eq!(first_word("'a b' rest"), Some("a b"));
        // An unbalanced quote keeps the rest rather than losing the word, as a shell would.
        assert_eq!(
            first_word("\"$JACK_PLUGIN_ROOT/x"),
            Some("$JACK_PLUGIN_ROOT/x")
        );
        assert_eq!(first_word(""), None);
        assert_eq!(first_word("   "), None);
    }

    /// A quoted command word with a space resolves inside the root, so the one file it names is
    /// found instead of a truncated prefix being reported missing.
    #[test]
    fn a_quoted_server_command_naming_a_real_file_is_not_flagged() {
        let dir = root("quoted");
        manifest(&dir, r#"{"name": "demo", "scope": "project"}"#);
        std::fs::create_dir_all(dir.join("srv")).unwrap();
        let path = dir.join("srv").join("my server.py");
        std::fs::write(&path, "").unwrap();
        let full = path.display().to_string().replace('"', "");
        std::fs::write(
            dir.join(MCP_FILE),
            format!(r#"{{"mcpServers":{{"p":{{"command":"\"{full}\""}}}}}}"#),
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.starts_with("mcp:")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A server dropped for a `${user_config.*}` placeholder is reported, not silently lost: the
    /// plugin is valid, but the server will never register.
    #[test]
    fn a_user_config_server_is_reported_as_not_registering() {
        let dir = root("userconfig");
        manifest(&dir, r#"{"name": "demo", "scope": "project"}"#);
        std::fs::write(
            dir.join(MCP_FILE),
            r#"{"mcpServers":{"p":{"command":"sh","args":["${user_config.token}"]}}}"#,
        )
        .unwrap();
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.contains("`p`") && f.contains("will not register")),
            "{}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The scope finding names the FILE the servers came from, so the author knows where to go.
    #[test]
    fn the_scope_finding_names_the_declaring_file() {
        let dir = root("source");
        manifest(
            &dir,
            r#"{"name": "demo", "mcpServers": {"p": {"command": "sh"}}}"#,
        );
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.contains("no `scope`") && f.contains("plugin.json#mcpServers")),
            "{}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Write a `hooks/hooks.json` whose single `SessionStart` command is `command`.
    fn hooks(dir: &Path, command: &str) {
        let path = dir.join("hooks");
        std::fs::create_dir_all(&path).expect("hooks dir");
        let doc = serde_json::json!({
            "hooks": {
                "SessionStart": [ { "hooks": [ { "type": "command", "command": command } ] } ]
            }
        });
        std::fs::write(path.join("hooks.json"), doc.to_string()).expect("hooks.json");
    }

    /// A minimal manifest plus a hooks block, so a hook-only root is otherwise valid.
    fn hook_root(tag: &str, command: &str) -> PathBuf {
        let dir = root(tag);
        manifest(&dir, r#"{"name": "demo"}"#);
        hooks(&dir, command);
        dir
    }

    /// The reported bug: `cat "${JACK_PLUGIN_ROOT}/hooks/x.md"` named `cat` as the program and a
    /// real file as its argument, yet validate flagged `cat` as "not a file in the plugin". With the
    /// referenced file present the root must be clean.
    #[test]
    fn a_program_run_on_an_existing_plugin_file_is_not_flagged() {
        let dir = hook_root(
            "program-reader",
            "cat \"${JACK_PLUGIN_ROOT}/hooks/existing.md\"",
        );
        std::fs::write(dir.join("hooks").join("existing.md"), "read me\n").unwrap();
        assert!(validate(&dir).ok(), "{}", validate(&dir).render());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Negative control: the fix must not make the hook check vacuous. A command that references a
    /// plugin file that is genuinely absent is still refused, and the finding names the path.
    #[test]
    fn a_hook_referencing_a_missing_plugin_file_is_still_flagged() {
        let dir = hook_root(
            "missing-ref",
            "cat \"${JACK_PLUGIN_ROOT}/hooks/missing.md\"",
        );
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("hooks:") && f.contains("missing.md")),
            "{}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression: the unbraced `$JACK_PLUGIN_ROOT/…` spelling a real plugin ships (see the golden
    /// example) still resolves and validates — the check did not regress the form that already worked.
    #[cfg(unix)]
    #[test]
    fn a_bare_jack_plugin_root_hook_script_still_validates() {
        use std::os::unix::fs::PermissionsExt;
        let dir = hook_root("bare-root", "$JACK_PLUGIN_ROOT/hooks/run.sh");
        let script = dir.join("hooks").join("run.sh");
        std::fs::write(&script, "#!/bin/sh\ncat >/dev/null\nexit 0\n").unwrap();
        let mut perm = std::fs::metadata(&script).unwrap().permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).unwrap();
        assert!(validate(&dir).ok(), "{}", validate(&dir).render());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A script the shell executes DIRECTLY (the command word names the script) must be `+x`, or
    /// the session cannot run it. Without this check a hook that will fail with 126 at run time
    /// would pass validation.
    #[cfg(unix)]
    #[test]
    fn a_directly_run_hook_script_must_be_executable() {
        let dir = hook_root("not-executable", "$JACK_PLUGIN_ROOT/hooks/run.sh");
        std::fs::write(
            dir.join("hooks").join("run.sh"),
            "#!/bin/sh\ncat >/dev/null\nexit 0\n",
        )
        .unwrap();
        // 0o644 — present and runnable as an argument, but not exec-able as a command.
        let report = validate(&dir);
        assert!(
            report
                .findings
                .iter()
                .any(|f| f.starts_with("hooks:") && f.contains("not executable")),
            "{}",
            report.render()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The same script, invoked through an interpreter, is READ rather than exec'd — so its mode is
    /// irrelevant and a `0o644` file must pass. This is what keeps the exec check off the
    /// `sh $ROOT/run.sh` form.
    #[cfg(unix)]
    #[test]
    fn a_hook_run_through_an_interpreter_need_not_be_executable() {
        let dir = hook_root("via-interpreter", "sh $JACK_PLUGIN_ROOT/hooks/run.sh");
        std::fs::write(
            dir.join("hooks").join("run.sh"),
            "#!/bin/sh\ncat >/dev/null\nexit 0\n",
        )
        .unwrap();
        assert!(!validate(&dir)
            .findings
            .iter()
            .any(|f| f.contains("not executable")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
