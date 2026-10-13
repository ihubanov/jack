//! Hidden, test-only surfaces (#56, #70, #175): `jack --dump-config <key>`,
//! `jack --dump-mcp [--json]`, `jack --dump-skills [--json]`, `jack --dump-hooks [--json]`,
//! `jack --dump-session [--json]`, `jack --dump-tasks [--json]`, and `jack --tasks-roundtrip
//! [--json]`.
//!
//! These are siblings of `--invoke-tool` (#46): absent from `--help`, present in the default
//! build, and **exit 2 on a harness/usage error** (unknown key, unreadable input) while exit 0
//! means the surface produced an answer. They exist so the conformance harnesses can gate
//! config-resolution, MCP-discovery, skill/hook accounting, and session-layout behavior from the
//! outside.
//!
//! ## What is implemented from the spec
//!
//! * `--dump-config <key>` resolves a top-level settings key through the **established**
//!   precedence (`docs/spec/config/config-resolution.md` §2.1), highest first: `--settings` (CLI),
//!   then **local** (`<cwd>/.jack/settings.local.json`), then **project**
//!   (`<cwd>/.jack/settings.json`), then **user** (`<config-home>/settings.json`). The
//!   resolved value is printed as a **bare string** (no JSON quoting) followed by a newline — the
//!   fixture compares stdout exactly. The **managed** layer's position is *not* established (§2.1)
//!   and is deliberately not consulted.
//! * `--dump-mcp [--json]` discovers `mcpServers` entries. The `mcpServers` **shape** and the
//!   locations that carry it are established (`docs/spec/mcp/mcp-client.md` §1: a
//!   `name → {command,args} | {type,url}` map declared in `.mcp.json`-style files, in
//!   `settings.json`, and via `--mcp-config`). Full discovery **precedence** across sources is
//!   pending jack-spec #58; the ordering below is provisional and flagged as a gap.
//! * `--dump-skills [--json]` accounts skills per load layer from Jack's own paths: managed
//!   `/etc/jack/skills`, user `<config-home>/skills`, project
//!   `<cwd>/.jack/skills`. A *skill* is a directory directly under a layer's `skills/`
//!   (name = its directory name). The #67 skill loader's validation/conditional gating is a
//!   separate seam; this surface reports directory accounting only.
//! * `--dump-hooks [--json]` flattens the `hooks` block (schema in
//!   `docs/spec/hooks/hook-events.md` §1 / fixture `hooks/hooks-config-schema.json`) across the
//!   settings layers into `{"<EventName>": [{matcher, command}]}`.
//! * `--dump-session [--json]` resolves the cwd's session layout
//!   (`docs/spec/session/session-store.md` §1): slug = cwd path with `/` → `-`, transcript =
//!   `<config-home>/projects/<slug>/<session-id>.jsonl`. The session id is the newest transcript
//!   in that project dir (the `--continue`-by-mtime rule, §5); `null` when none exists yet.
//!
//! ## Clean-room note
//!
//! Everything here is reproduced from the spec pages and captured fixtures, never from the
//! reference source tree.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use jack_config::{read_layer, read_mcp_servers, resolve_config_home, SettingsLayers};
use jack_tasks::TaskBoard;
use serde_json::{json, Value};

/// The cwd, config home, and resolved settings-layer paths every dump surface needs.
struct Context {
    cwd: PathBuf,
    config_home: PathBuf,
    layers: SettingsLayers,
}

/// Resolve the cwd, `$HOME`, and the four settings-layer paths. `None` (with a diagnostic) when
/// the environment is unusable — a harness error, so the caller exits 2.
fn context() -> Option<Context> {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(err) => {
            eprintln!("error: cannot determine the current directory: {err}");
            return None;
        }
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        eprintln!("error: HOME is not set");
        return None;
    };
    let config_dir = jack_config::env_first_set(jack_config::CONFIG_DIR_KEYS);
    let config_home = resolve_config_home(config_dir.as_deref(), &home);
    let layers = SettingsLayers::resolve(&cwd, &config_home);
    Some(Context {
        cwd,
        config_home,
        layers,
    })
}

/// `jack --dump-config <key> [--settings <file-or-json>]`.
///
/// Resolve `<key>` across the settings layers in precedence order and print the winning value
/// as a bare string + newline. Exit 2 when the key is absent from every layer, when a layer is
/// malformed, or when `--settings` cannot be parsed.
pub fn dump_config(key: &str, settings: Option<&str>) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };

    // `--settings`: a JSON string or a path to a JSON file (cli-surface.md §3).
    let cli_settings = match settings {
        None => None,
        Some(raw) => match parse_json_or_file(raw) {
            Ok(value) => Some(value),
            Err(err) => {
                eprintln!(
                    "error: --settings is neither valid JSON nor a readable JSON file: {err}"
                );
                return ExitCode::from(2);
            }
        },
    };

    // Highest precedence first (§2.1). The managed layer is omitted: its position is not
    // established and is not part of the documented order.
    let mut ordered: Vec<Value> = Vec::new();
    if let Some(value) = cli_settings {
        ordered.push(value);
    }
    for (label, path) in [
        ("local", &ctx.layers.local),
        ("project", &ctx.layers.project),
        ("user", &ctx.layers.user),
    ] {
        match read_layer(path) {
            Ok(Some(value)) => ordered.push(value),
            Ok(None) => {}
            Err(err) => {
                eprintln!(
                    "error: cannot read {label} settings at {}: {err}",
                    path.display()
                );
                return ExitCode::from(2);
            }
        }
    }

    for layer in ordered {
        if let Some(value) = layer.get(key) {
            print_bare(value);
            return ExitCode::SUCCESS;
        }
    }
    eprintln!("error: unknown config key '{key}'");
    ExitCode::from(2)
}

/// One discovered MCP server, flattened to the dump shape `{name, source, command, args}`.
struct DiscoveredServer {
    name: String,
    source: &'static str,
    command: Option<String>,
    args: Vec<String>,
}

/// `jack --dump-mcp [--json] [--mcp-config <json-or-file>]`.
///
/// Discover `mcpServers` from the spec-established locations and print them. With `--json` the
/// output is a JSON array of `{name, source, command, args}`; without it, one tab-separated line
/// per server. Exit 2 on a malformed `--mcp-config`.
pub fn dump_mcp(json_out: bool, mcp_config: Option<&str>) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };

    // Discovery order — **provisional pending #58**. It uses the established settings precedence
    // (local > project > user, §2.1) and treats `--mcp-config` as highest (CLI input, §1); the
    // rank of a project `.mcp.json` relative to the settings layers is *not* established.
    let sources: Vec<(&'static str, PathBuf)> = vec![
        ("local-settings", ctx.layers.local.clone()),
        ("project-settings", ctx.layers.project.clone()),
        ("project-mcp-file", ctx.cwd.join(".mcp.json")),
        ("user-settings", ctx.layers.user.clone()),
    ];

    let mut found: Vec<DiscoveredServer> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    // `--mcp-config` first (highest precedence): a JSON string or a file with an `mcpServers` map.
    if let Some(raw) = mcp_config {
        let root = match parse_json_or_file(raw) {
            Ok(value) => value,
            Err(err) => {
                eprintln!(
                    "error: --mcp-config is neither valid JSON nor a readable JSON file: {err}"
                );
                return ExitCode::from(2);
            }
        };
        append_servers(&mut found, &mut seen, "cli", servers_map(&root));
    }

    for (source, path) in sources {
        let map = match read_mcp_servers(&path) {
            Ok(map) => map,
            Err(err) => {
                eprintln!(
                    "error: cannot read MCP servers from {}: {err}",
                    path.display()
                );
                return ExitCode::from(2);
            }
        };
        append_servers(&mut found, &mut seen, source, map);
    }

    found.sort_by(|a, b| a.name.cmp(&b.name));

    if json_out {
        let array: Vec<Value> = found
            .iter()
            .map(|server| {
                json!({
                    "name": server.name,
                    "source": server.source,
                    "command": server.command,
                    "args": server.args,
                })
            })
            .collect();
        println!("{}", Value::Array(array));
    } else {
        for server in &found {
            let command = server.command.as_deref().unwrap_or("");
            println!(
                "{}\t{}\t{} {}",
                server.name,
                server.source,
                command,
                server.args.join(" ")
            );
        }
    }
    ExitCode::SUCCESS
}

/// Append servers from a raw `mcpServers` map, skipping names already seen (first source wins).
fn append_servers(
    found: &mut Vec<DiscoveredServer>,
    seen: &mut Vec<String>,
    source: &'static str,
    map: Option<std::collections::BTreeMap<String, Value>>,
) {
    let Some(map) = map else {
        return;
    };
    for (name, config) in map {
        if seen.iter().any(|s| s == &name) {
            continue;
        }
        seen.push(name.clone());
        let command = config
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let args = config
            .get("args")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        found.push(DiscoveredServer {
            name,
            source,
            command,
            args,
        });
    }
}

/// Extract the `mcpServers` object from a parsed `--mcp-config` value (cli-surface.md §3).
fn servers_map(root: &Value) -> Option<std::collections::BTreeMap<String, Value>> {
    let object = root.get("mcpServers").and_then(Value::as_object)?;
    Some(
        object
            .iter()
            .map(|(name, config)| (name.clone(), config.clone()))
            .collect(),
    )
}

/// Print a resolved settings value as a bare scalar: a string is printed unquoted; any other
/// JSON value is printed compactly. The fixture compares stdout exactly (`"LOCAL\n"`).
fn print_bare(value: &Value) {
    match value {
        Value::String(text) => println!("{text}"),
        other => println!("{other}"),
    }
}

/// Parse `--settings` / `--mcp-config`: accept inline JSON first, else a path to a JSON file
/// (cli-surface.md §3: "a JSON file or a JSON string").
fn parse_json_or_file(raw: &str) -> Result<Value, String> {
    if let Ok(value) = serde_json::from_str(raw) {
        return Ok(value);
    }
    let path = Path::new(raw);
    if path.is_file() {
        let text = std::fs::read_to_string(path).map_err(|err| err.to_string())?;
        return serde_json::from_str(&text).map_err(|err| err.to_string());
    }
    Err("not inline JSON and not an existing file".to_owned())
}

/// `jack --dump-skills [--json]`.
///
/// Account skills per load layer from the observed paths (skills-subagents-teams.md §1.1). A
/// *skill* is a directory directly under a layer's `skills/`; its name is the directory name.
/// Emits `{managed, user, project, counts:{managed,user,project}}` with `--json`.
pub fn dump_skills(json_out: bool) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    let managed = skill_names(&jack_config::managed_content_dir().join("skills"));
    let user = skill_names(&ctx.config_home.join("skills"));
    let project = skill_names(
        &ctx.cwd
            .join(jack_config::PROJECT_SETTINGS_DIR)
            .join("skills"),
    );

    let value = json!({
        "managed": managed,
        "user": user,
        "project": project,
        "counts": {
            "managed": managed.len(),
            "user": user.len(),
            "project": project.len(),
        },
    });
    if json_out {
        println!("{value}");
    } else {
        println!(
            "managed={} user={} project={}",
            managed.len(),
            user.len(),
            project.len()
        );
        for (source, names) in [
            ("managed", &managed),
            ("user", &user),
            ("project", &project),
        ] {
            for name in names {
                println!("{source}\t{name}");
            }
        }
    }
    ExitCode::SUCCESS
}

/// The skill names (subdirectory names) directly under a layer's `skills/` directory; sorted.
/// A missing/unreadable directory yields an empty list.
fn skill_names(dir: &Path) -> Vec<String> {
    let mut names = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                if let Some(name) = entry.file_name().to_str() {
                    names.push(name.to_owned());
                }
            }
        }
    }
    names.sort();
    names
}

/// `jack --dump-hooks [--json]`.
///
/// Flatten the `hooks` block of every settings layer (hook-events.md §1 /
/// `hooks/hooks-config-schema.json`) into `{"<EventName>": [{matcher, command}]}`. Hook arrays
/// **combine** across layers; the observed layers are aggregated user → project → local. (`§2.1`
/// marks the exact hook-array merge semantics as not established.)
pub fn dump_hooks(json_out: bool) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };

    let mut by_event: std::collections::BTreeMap<String, Vec<Value>> =
        std::collections::BTreeMap::new();
    for (label, path) in [
        ("user", &ctx.layers.user),
        ("project", &ctx.layers.project),
        ("local", &ctx.layers.local),
    ] {
        match read_layer(path) {
            Ok(Some(root)) => append_hooks(&mut by_event, root.get("hooks")),
            Ok(None) => {}
            Err(err) => {
                eprintln!(
                    "error: cannot read {label} settings at {}: {err}",
                    path.display()
                );
                return ExitCode::from(2);
            }
        }
    }

    let object: serde_json::Map<String, Value> = by_event
        .into_iter()
        .map(|(event, hooks)| (event, Value::Array(hooks)))
        .collect();
    let value = Value::Object(object);
    if json_out {
        println!("{value}");
    } else if let Value::Object(events) = &value {
        for (event, hooks) in events {
            if let Value::Array(hooks) = hooks {
                for hook in hooks {
                    println!(
                        "{}\t{}\t{}",
                        event,
                        hook.get("matcher").and_then(Value::as_str).unwrap_or(""),
                        hook.get("command").and_then(Value::as_str).unwrap_or("")
                    );
                }
            }
        }
    }
    ExitCode::SUCCESS
}

/// Append one layer's `hooks` object to the per-event accumulator.
fn append_hooks(
    by_event: &mut std::collections::BTreeMap<String, Vec<Value>>,
    hooks: Option<&Value>,
) {
    let Some(events) = hooks.and_then(Value::as_object) else {
        return;
    };
    for (event, containers) in events {
        let Some(containers) = containers.as_array() else {
            continue;
        };
        for container in containers {
            let matcher = container.get("matcher").cloned().unwrap_or(Value::Null);
            let Some(inner) = container.get("hooks").and_then(Value::as_array) else {
                continue;
            };
            for hook in inner {
                if let Some(command) = hook.get("command").and_then(Value::as_str) {
                    by_event.entry(event.clone()).or_default().push(json!({
                        "matcher": matcher,
                        "command": command,
                    }));
                }
            }
        }
    }
}

/// `jack --dump-session [--json]`.
///
/// Resolve the cwd's session layout (session-store.md §1/§5): `project_slug` = cwd with `/` → `-`;
/// `transcript_path` = `<config-home>/projects/<slug>/<session-id>.jsonl`, the newest transcript
/// (the `--continue`-by-mtime rule). `session_id`/`transcript_path` are `null` when no transcript
/// exists yet.
pub fn dump_session(json_out: bool) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    let slug = ctx.cwd.to_string_lossy().replace('/', "-");
    let project_dir = ctx.config_home.join("projects").join(&slug);
    let (session_id, transcript_path) = match newest_jsonl(&project_dir) {
        Some(path) => {
            let id = path
                .file_stem()
                .and_then(|stem| stem.to_str())
                .unwrap_or_default();
            (
                Value::String(id.to_owned()),
                Value::String(path.to_string_lossy().into_owned()),
            )
        }
        None => (Value::Null, Value::Null),
    };

    let value = json!({
        "session_id": session_id,
        "project_slug": slug,
        "transcript_path": transcript_path,
        "cwd": ctx.cwd.to_string_lossy(),
    });
    if json_out {
        println!("{value}");
    } else {
        println!("session_id\t{session_id}");
        println!("project_slug\t{slug}");
        println!("transcript_path\t{transcript_path}");
        println!("cwd\t{}", ctx.cwd.display());
    }
    ExitCode::SUCCESS
}

/// The most recently modified `*.jsonl` directly under `dir`, if any.
fn newest_jsonl(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let modified = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        if best
            .as_ref()
            .map(|(best_time, _)| modified > *best_time)
            .unwrap_or(true)
        {
            best = Some((modified, path));
        }
    }
    best.map(|(_, path)| path)
}

/// `jack --dump-tools [--json]` (#140).
///
/// Print the **advertised model tool array**: the exact `{name, description, input_schema}`
/// definitions the live turn sends to the model, built from the same `jack_tools::default_set()`
/// plus the beast/SAGE tools ([`crate::sage::register`]). With `--json` the whole array is emitted
/// as one JSON value; otherwise one tool name per line. This is the wire-side answer to "which
/// tools can the model call", and the artifact that proves the SAGE kanban tools are advertised.
pub fn dump_tools(json_out: bool) -> ExitCode {
    let mut set = jack_tools::default_set();
    crate::sage::register(&mut set);
    let defs: Vec<Value> = set
        .names()
        .filter_map(|name| set.get(name))
        .map(|tool| {
            json!({
                "name": tool.name(),
                "description": tool.description(),
                "input_schema": tool.schema(),
            })
        })
        .collect();
    if json_out {
        println!("{}", Value::Array(defs));
    } else {
        for def in &defs {
            println!("{}", def["name"].as_str().unwrap_or_default());
        }
    }
    ExitCode::SUCCESS
}

/// `jack --dump-tasks [--json]` (#175).
///
/// List the **on-disk task board** at `<config-home>/tasks` (`docs/spec/core/task-board.md` §1):
/// one directory per entry, each with a `.lock` (empty) and a `.highwatermark` (a bare decimal).
/// The board root comes from the ONE config-home resolver (via [`Context::config_home`]). With
/// `--json` the whole board is one JSON value; otherwise one `id` per line. A missing board root
/// is an **empty** board, not an error; an entry whose `.highwatermark` is present but not a
/// canonical decimal is a harness error (exit 2), not a silent zero.
pub fn dump_tasks(json_out: bool) -> ExitCode {
    let Some(ctx) = context() else {
        return ExitCode::from(2);
    };
    let board = TaskBoard::new(&ctx.config_home);
    let entries = match board.list() {
        Ok(entries) => entries,
        Err(err) => {
            eprintln!(
                "error: cannot read the task board at {}: {err}",
                board.root().display()
            );
            return ExitCode::from(2);
        }
    };
    if json_out {
        let items: Vec<Value> = entries
            .iter()
            .map(|e| {
                json!({
                    "id": e.id,
                    "highwatermark": e.highwatermark,
                    "locked": e.locked,
                })
            })
            .collect();
        let value = json!({
            "board": board.root().to_string_lossy(),
            "count": entries.len(),
            "entries": items,
        });
        println!("{value}");
    } else {
        for e in &entries {
            let hwm = e
                .highwatermark
                .map(|v| v.to_string())
                .unwrap_or_else(|| "-".to_owned());
            println!("{}\t{}\t{}", e.id, hwm, e.locked);
        }
    }
    ExitCode::SUCCESS
}

/// `jack --tasks-roundtrip [--json]` (#175).
///
/// A **self-contained** board read/write proof through the shipped binary: create a scratch board
/// (never the operator's config home), write three entries with `.lock` + `.highwatermark`, read
/// them back, and verify each `.lock` is empty and each `.highwatermark` round-trips byte-exactly
/// (`docs/spec/core/task-board.md` §2/§3). Prints one step per line; exits non-zero if any
/// invariant does not hold. Mirrors `--sage-board`: a round trip that needs no live node and no
/// provider, so a CI artifact can prove the surface without touching real state.
pub fn tasks_roundtrip(json_out: bool) -> ExitCode {
    use std::fs;

    let scratch = std::env::temp_dir().join(format!(
        "jack-tasks-roundtrip-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let mut steps: Vec<String> = Vec::new();
    let mut ok = true;
    let check = |name: &str, good: bool, steps: &mut Vec<String>, ok: &mut bool| {
        steps.push(format!("{}: {name}", if good { "ok" } else { "FAIL" }));
        if !good {
            *ok = false;
        }
    };

    let board = TaskBoard::new(&scratch);
    check(
        "board rooted in a scratch dir",
        board.root().starts_with(&scratch),
        &mut steps,
        &mut ok,
    );

    for (id, hwm) in [("t-1", 1u64), ("t-2", 2), ("t-3", 3)] {
        let created = board
            .create_entry(id)
            .and_then(|_| board.set_highwatermark(id, hwm));
        check(
            &format!("create {id}"),
            created.is_ok(),
            &mut steps,
            &mut ok,
        );
    }

    // `.lock` is empty (0 bytes) — the observed shape (§3).
    for id in ["t-1", "t-2", "t-3"] {
        let empty = fs::metadata(board.lock_path(id))
            .map(|m| m.len() == 0)
            .unwrap_or(false);
        check(&format!("{id} .lock is empty"), empty, &mut steps, &mut ok);
    }

    // The high-water mark round-trips, byte-exact and with NO trailing newline (§2).
    for (id, hwm) in [("t-1", 1u64), ("t-2", 2), ("t-3", 3)] {
        let read = board.read_highwatermark(id).ok().flatten();
        check(
            &format!("{id} .highwatermark == {hwm}"),
            read == Some(hwm),
            &mut steps,
            &mut ok,
        );
        let raw = fs::read(board.highwatermark_path(id)).unwrap_or_default();
        check(
            &format!("{id} raw bytes == {:?}", hwm.to_string()),
            raw == hwm.to_string().into_bytes(),
            &mut steps,
            &mut ok,
        );
    }

    let _ = fs::remove_dir_all(&scratch);

    if json_out {
        println!(
            "{}",
            json!({"board": scratch.to_string_lossy(), "ok": ok, "steps": steps})
        );
    } else {
        for step in &steps {
            println!("{step}");
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}
