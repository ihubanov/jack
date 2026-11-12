//! The `/takeover` importer (#558) — importing work from an upstream CLI installation into Jack.
//!
//! `detect` · `config` · `session <uuid|latest|list|info>`, with `--dry-run` · `--force` ·
//! `--project-only` · `--global-only` · `--root DIR`.
//!
//! The whole surface obeys one rule (spec §1): **nothing live transfers.** The source is read-only
//! under every flag (§4), no process state crosses (§5.4), and the run writes files and exits — it
//! starts nothing.
//!
//! Streams and exit codes (§3.3): the values a caller acts on (counts, the resume line) go to
//! stdout; diagnostics go to stderr; `1` means the action failed or a write was refused, and leaves
//! stdout empty.

pub mod config_import;
pub mod ident;
pub mod report;
pub mod session;
pub mod source;

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};

use self::config_import::Scope;
use self::report::{Action, Report};

/// `jack takeover` — import work from an upstream CLI installation.
#[derive(Debug, Args)]
pub struct TakeoverArgs {
    /// What to do.
    #[command(subcommand)]
    pub command: TakeoverCommand,
}

/// The three takeover verbs (spec §3.1).
#[derive(Debug, Subcommand)]
pub enum TakeoverCommand {
    /// Report what the source install holds, without writing anything
    Detect(DetectArgs),
    /// Copy agents, skills, commands and hooks into Jack
    Config(ConfigArgs),
    /// List, inspect or copy recorded sessions
    Session(SessionArgs),
}

/// `takeover detect` — recon; always the first command (spec §3.2).
#[derive(Debug, Args)]
pub struct DetectArgs {
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

/// `takeover config` (spec §5.1).
#[derive(Debug, Args)]
pub struct ConfigArgs {
    /// Report what would happen, without writing anywhere.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace an existing Jack file instead of refusing.
    #[arg(long)]
    pub force: bool,
    /// Only the repository's own `.jack` layer.
    #[arg(long, conflicts_with = "global_only")]
    pub project_only: bool,
    /// Only the config home's layer.
    #[arg(long)]
    pub global_only: bool,
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

/// `takeover session <uuid|latest|list|info>` (spec §3.1).
///
/// The slot after `session` accepts **either** a verb or a session id, and clap cannot model that as
/// an optional subcommand: given `session 90b2e6c7-…`, a `#[command(subcommand)]` field makes clap
/// reject the id as an *unrecognized subcommand* before the positional is ever considered. So the
/// slot is a plain positional and [`run_session`] dispatches on it, which keeps all six invocations
/// in the shipped sub-agent prompt (spec §1) parseable.
#[derive(Debug, Args)]
pub struct SessionArgs {
    /// The verb (`list`, `info`) or a session id, or `latest`.
    #[arg(value_name = "uuid|latest|list|info")]
    pub verb: String,
    /// The session id, for `info`.
    #[arg(value_name = "uuid")]
    pub uuid: Option<String>,
    /// Report what would happen, without writing anywhere.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace an existing Jack transcript instead of refusing.
    #[arg(long)]
    pub force: bool,
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

/// Run `takeover` and map the outcome to an exit code (§3.3).
#[must_use]
pub fn run(args: &TakeoverArgs) -> std::process::ExitCode {
    match &args.command {
        TakeoverCommand::Detect(a) => run_detect(a),
        TakeoverCommand::Config(a) => run_config(a),
        TakeoverCommand::Session(a) => run_session(a),
    }
}

fn fail(message: &str) -> std::process::ExitCode {
    // Diagnostics to stderr only; stdout stays empty (§3.3).
    eprintln!("takeover: {message}");
    std::process::ExitCode::from(1)
}

/// `detect` — everything a caller needs to choose its next command (§3.2).
fn run_detect(args: &DetectArgs) -> std::process::ExitCode {
    let root = match source::resolve(args.root.as_deref()) {
        Ok(root) => root,
        Err(e) => return fail(&e),
    };
    if !source::is_readable_dir(&root.path) {
        return fail(&format!(
            "source root {} is missing or unreadable",
            root.path.display()
        ));
    }
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e),
    };
    println!(
        "source root: {} (from {})",
        root.path.display(),
        root.origin.label()
    );
    println!("jack home:   {}", home.display());
    println!("categories:");
    for (label, count) in config_import::counts(&root.path) {
        println!("  {label:<9} {count}");
    }
    let entries = session::scan(&root.path);
    println!("sessions: {}", entries.len());
    for entry in entries.iter().take(20) {
        let mut probe = entry.clone();
        // A summary read, not a full scan: a real tree holds thousands of transcripts (§3.2).
        let _ = session::inspect_bounded(&mut probe, Some(session::SUMMARY_RECORDS));
        let cwd = probe
            .recorded_cwd
            .as_ref()
            .map_or_else(|| "(no cwd)".to_string(), |c| c.display().to_string());
        let held = if session::held_under(&home, &probe.id).is_some() {
            "held"
        } else {
            "new"
        };
        println!("  {}  {:>10}  {held}  {cwd}", probe.id, probe.size);
    }
    if entries.len() > 20 {
        println!("  … {} more", entries.len() - 20);
    }
    std::process::ExitCode::SUCCESS
}

/// `config` (§5.1).
fn run_config(args: &ConfigArgs) -> std::process::ExitCode {
    let scope = if args.project_only {
        Scope::ProjectOnly
    } else if args.global_only {
        Scope::GlobalOnly
    } else {
        Scope::Both
    };
    let root = match source::resolve(args.root.as_deref()) {
        Ok(root) => root,
        Err(e) => return fail(&e),
    };
    if !source::is_readable_dir(&root.path) {
        return fail(&format!(
            "source root {} is missing or unreadable",
            root.path.display()
        ));
    }
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e),
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => return fail(&format!("cannot determine the current directory: {e}")),
    };
    let report = match config_import::run(&root.path, &home, &cwd, scope, args.dry_run, args.force)
    {
        Ok(report) => report,
        Err(e) => return fail(&e),
    };
    emit(&report, args.dry_run)
}

/// `session <uuid|latest|list|info>` (§5.2, §5.3).
fn run_session(args: &SessionArgs) -> std::process::ExitCode {
    match (args.verb.as_str(), args.uuid.as_deref()) {
        ("list", None) => session_list(args.root.as_deref()),
        ("info", Some(uuid)) => session_info(args.root.as_deref(), uuid),
        // A verb with a missing argument, or a verb with a stray positional.
        ("list", Some(_)) => fail("usage: takeover session list"),
        ("info", None) => fail("usage: takeover session info <uuid>"),
        // `latest` and a bare id both import; neither takes a second positional.
        (target, None) => session_import(args.root.as_deref(), target, args.dry_run, args.force),
        // A session id followed by another token: a usage error that writes nothing.
        _ => fail("usage: takeover session <uuid|latest|list|info>"),
    }
}

fn session_list(root_arg: Option<&Path>) -> std::process::ExitCode {
    let root = match source::resolve(root_arg) {
        Ok(root) => root,
        Err(e) => return fail(&e),
    };
    if !source::is_readable_dir(&root.path) {
        return fail(&format!(
            "source root {} is missing or unreadable",
            root.path.display()
        ));
    }
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e),
    };
    let entries = session::scan(&root.path);
    if entries.is_empty() {
        // An empty source is a finding, not a failure (§3.3).
        println!("no sessions found under {}", root.path.display());
        return std::process::ExitCode::SUCCESS;
    }
    println!("{:<38} {:<12} {:>10}  {}", "id", "started", "bytes", "cwd");
    for entry in &entries {
        let mut probe = entry.clone();
        let _ = session::inspect_bounded(&mut probe, Some(session::SUMMARY_RECORDS));
        let started = probe
            .first_ts
            .as_deref()
            .map_or_else(|| "-".to_string(), |t| t.to_string());
        let cwd = probe
            .recorded_cwd
            .as_ref()
            .map_or_else(|| "(no cwd)".to_string(), |c| c.display().to_string());
        let held = if session::held_under(&home, &probe.id).is_some() {
            " [held]"
        } else {
            ""
        };
        println!(
            "{:<38} {:<12} {:>10}  {cwd}{held}",
            probe.id, started, probe.size
        );
    }
    std::process::ExitCode::SUCCESS
}

fn session_info(root_arg: Option<&Path>, uuid: &str) -> std::process::ExitCode {
    let root = match source::resolve(root_arg) {
        Ok(root) => root,
        Err(e) => return fail(&e),
    };
    if !source::is_readable_dir(&root.path) {
        return fail(&format!(
            "source root {} is missing or unreadable",
            root.path.display()
        ));
    }
    let entries = session::scan(&root.path);
    let Some(mut entry) = entries.into_iter().find(|e| e.id == uuid) else {
        return fail(&format!("no session with id {uuid} in the source install"));
    };
    if let Err(e) = session::inspect(&mut entry) {
        return fail(&format!("read {}: {e}", entry.path.display()));
    }
    println!("id:       {}", entry.id);
    println!("source:   {}", entry.path.display());
    println!("slug:     {}", entry.source_slug);
    println!("bytes:    {}", entry.size);
    println!(
        "cwd:      {}",
        entry.recorded_cwd.as_ref().map_or_else(
            || "(none recorded)".to_string(),
            |c| c.display().to_string()
        )
    );
    println!("first:    {}", entry.first_ts.as_deref().unwrap_or("-"));
    println!("last:     {}", entry.last_ts.as_deref().unwrap_or("-"));
    println!("records:  {}", entry.records);
    let mut kinds: Vec<(String, usize)> = entry.type_counts.into_iter().collect();
    kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    println!("types:");
    for (kind, count) in kinds {
        println!("  {kind:<28} {count}");
    }
    std::process::ExitCode::SUCCESS
}

fn session_import(
    root_arg: Option<&Path>,
    target: &str,
    dry_run: bool,
    force: bool,
) -> std::process::ExitCode {
    let root = match source::resolve(root_arg) {
        Ok(root) => root,
        Err(e) => return fail(&e),
    };
    if !source::is_readable_dir(&root.path) {
        return fail(&format!(
            "source root {} is missing or unreadable",
            root.path.display()
        ));
    }
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e),
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => return fail(&format!("cannot determine the current directory: {e}")),
    };

    let entries = session::scan(&root.path);
    let mut entry = if target == "latest" {
        // `scan` already carries each transcript's mtime from its metadata, and `latest` ranks on
        // exactly that (§5.3) — so picking the newest needs NO content read. Inspecting every entry
        // first would read the whole `projects/` tree to answer a metadata question: the observed
        // install holds 3 959 transcripts, the largest 384 MB, so that is gigabytes for nothing.
        match session::latest(&entries) {
            Some(found) => {
                let mut chosen = found.clone();
                if let Err(err) = session::inspect(&mut chosen) {
                    return fail(&format!("read {}: {err}", chosen.path.display()));
                }
                chosen
            }
            None => return fail("the source install holds no sessions"),
        }
    } else {
        match entries.into_iter().find(|e| e.id == target) {
            Some(mut e) => {
                if let Err(err) = session::inspect(&mut e) {
                    return fail(&format!("read {}: {err}", e.path.display()));
                }
                e
            }
            None => {
                return fail(&format!(
                    "no session with id {target} in the source install"
                ))
            }
        }
    };

    let mut report = Report::default();
    let action = match session::import_one(&home, &entry, dry_run, force, &mut report) {
        Ok(action) => action,
        Err(e) => return fail(&e),
    };
    if action == Action::Refused {
        for path in report.refused_paths() {
            eprintln!(
                "takeover: refusing to overwrite {} (pass --force)",
                path.display()
            );
        }
        return std::process::ExitCode::from(1);
    }
    for item in &report.items {
        eprintln!("{}", item.row());
    }
    // §7: the line goes to stdout, and only on success — a resume line printed beside an exit 1
    // would hand the caller a command that cannot work.
    if let Some(recorded) = entry.recorded_cwd.clone() {
        println!("{}", session::resume_line(&entry.id, &recorded, &cwd));
    } else {
        eprintln!(
            "takeover: {} records no cwd; continue it from the directory it was run in",
            entry.id
        );
    }
    std::process::ExitCode::SUCCESS
}

/// Print a config report and choose the exit code (§3.3, §3.5).
fn emit(report: &Report, dry_run: bool) -> std::process::ExitCode {
    if report.any_refused() {
        for path in report.refused_paths() {
            eprintln!(
                "takeover: refusing to overwrite {} (pass --force)",
                path.display()
            );
        }
        return std::process::ExitCode::from(1);
    }
    for item in &report.items {
        println!("{}", item.row());
    }
    if !report.any_write() {
        // "There was nothing to import" is a finding, not a failure (§3.3).
        eprintln!("takeover: nothing to import");
    } else if dry_run {
        eprintln!("takeover: dry run — nothing was written");
    }
    std::process::ExitCode::SUCCESS
}
