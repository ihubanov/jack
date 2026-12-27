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

pub mod adopt;
pub mod config_import;
pub mod ident;
pub mod merge;
pub mod plugins;
pub mod report;
pub mod session;
pub mod source;

use std::path::{Path, PathBuf};

use clap::{Args, Subcommand};

use self::config_import::Scope;
use self::report::{Action, Layer, Report};

/// `jack takeover` — import work from an upstream CLI installation.
///
/// This is the `Takeover` variant's inner type in `main.rs`'s `Cli`, and it is ALSO the type the
/// in-session `/takeover` command parses into (#587), through [`TakeoverInvocation`]: one clap
/// grammar serves both, so `/takeover` accepts exactly the words the CLI accepts and refuses
/// exactly the ones it refuses.
#[derive(Debug, Args)]
pub struct TakeoverArgs {
    /// What to do.
    #[command(subcommand)]
    pub command: TakeoverCommand,
}

/// The whole `takeover <verb> …` invocation, for a caller that parses a full argv of its own
/// (#587 — the in-session `/takeover` command).
///
/// `main.rs`'s `Cli` already nests these same types under its `Takeover` variant, so this is not a
/// second grammar: it is the smallest wrapper that puts [`TakeoverCommand`] where clap expects a
/// subcommand, which a bare [`TakeoverArgs`] cannot do on its own (`TakeoverArgs` is the *contents*
/// of a subcommand, not the command).
// gate: only `slash::parse_takeover` constructs it, and that has no caller outside the TUI
// surface and the `slash` tests — the same split as `slash::help_text`.
#[cfg(any(test, feature = "tui"))]
#[derive(Debug, clap::Parser)]
pub struct TakeoverInvocation {
    /// What to do.
    #[command(subcommand)]
    pub command: TakeoverCommand,
}

#[cfg(any(test, feature = "tui"))]
impl TakeoverInvocation {
    /// The importer's arguments.
    #[must_use]
    pub fn into_args(self) -> TakeoverArgs {
        TakeoverArgs {
            command: self.command,
        }
    }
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
    /// List and install the source install's plugins
    Plugins(PluginsArgs),
    /// Port the source's newer edits onto the adopted plugin, by 3-way merge
    Merge(MergeArgs),
}

/// `takeover merge` (#793).
///
/// Re-takeover: the source kept being edited and so did Jack, so a newer source item is merged
/// section by section onto the adopted copy instead of `exists, kept` leaving it behind or
/// `--force` replacing Jack's own work. Additive by default, behind `JACK_TAKEOVER_AGENTIC`.
#[derive(Debug, Args)]
pub struct MergeArgs {
    /// Report the whole plan and both diffs, writing nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Which items to apply: `all` (default), `none`, or comma-separated names.
    #[arg(long, value_name = "all|none|NAMES", default_value = "all")]
    pub accept: String,
    /// The source session whose own edits are the evidence (an id, or `latest`).
    #[arg(long, value_name = "uuid|latest")]
    pub session: Option<String>,
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Undo the last real merge: restore its snapshot and stop.
    #[arg(long)]
    pub rollback: bool,
}

/// `takeover plugins` (#741).
///
/// `--root DIR` names the source install; `--dry-run` reports the plan without writing; `--force`
/// replaces an existing pin instead of skipping it. Any trailing names narrow the run to those
/// plugins (a typo is refused rather than ignored, so "installed nothing" always has an owner).
#[derive(Debug, Args)]
pub struct PluginsArgs {
    /// Only these plugins (bare name or `<name>@<source>`); the default is every recorded plugin.
    #[arg(value_name = "PLUGIN")]
    pub only: Vec<String>,
    /// Report what would happen, without writing anywhere.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace an existing pin instead of skipping it.
    #[arg(long)]
    pub force: bool,
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Install user-wide instead of into this project's `.jack/`.
    ///
    /// #329: the default is PROJECT. A takeover adopts one migrated project's plugins, so pinning
    /// them user-wide enlisted every session on the machine — and a plugin copied without its
    /// dependencies then failed a hook on every tool call everywhere. A user-wide install is the
    /// deliberate choice, so it takes the flag rather than the default.
    #[arg(long)]
    pub user: bool,
}

/// `takeover detect` — recon; always the first command (spec §3.2).
#[derive(Debug, Args)]
pub struct DetectArgs {
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Show at most N sessions (default: every session — a list never hides rows behind a cap);
    /// in-session it is one page (#736 d).
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// In-session only (#736 d): list every project instead of narrowing to the current one and
    /// collapsing the automated ones. Accepted and ignored by the CLI, which always lists all.
    #[arg(long)]
    pub all_projects: bool,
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
    /// The verb (`list`, `info`) or a session id, or `latest`. **Absent** for a bare
    /// `takeover session`, which is the interactive picker on a TTY (#589).
    #[arg(value_name = "uuid|latest|list|info")]
    pub verb: Option<String>,
    /// The session id, for `info`.
    #[arg(value_name = "uuid")]
    pub uuid: Option<String>,
    /// Report what would happen, without writing anywhere.
    #[arg(long)]
    pub dry_run: bool,
    /// Replace an existing Jack transcript instead of refusing.
    #[arg(long)]
    pub force: bool,
    /// Show at most N sessions (default: every session — a list never hides rows behind a cap);
    /// in-session it is one page (#736 d).
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
    /// In-session only (#736 d): list every project instead of narrowing to the current one and
    /// collapsing the automated ones.
    #[arg(long)]
    pub all_projects: bool,
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
}

/// Where a verb's two streams go (§3.3).
///
/// The importer has exactly two outputs and they mean different things: **stdout** carries the
/// values a caller acts on (counts, rows, the resume line) and **stderr** carries diagnostics. A
/// caller that renders the run somewhere other than a terminal — the in-session `/takeover`
/// command, whose transcript is not stdout — needs the same strings, not a re-implementation of
/// them. So the verbs write through this seam rather than through `println!`/`eprintln!` directly,
/// and both surfaces run the SAME rendering code (#587).
///
/// An enum rather than a pair of boxed closures: the captured arm owns two `String`s, so there is
/// no aliasing question to reason about and no allocation per line. The CLI arm writes through
/// unchanged, so the importer's terminal output is byte-for-byte what it was before #587.
enum Streams {
    /// The CLI path — write straight through, exactly as the importer always did.
    Stdio,
    /// The in-session path — accumulate both streams, tagged by which one each line came from.
    ///
    /// Gated with [`capture`]: a default-feature build has no in-session surface, so this variant
    /// would be "never constructed" and `-D warnings` refuses that.
    #[cfg(any(test, feature = "tui"))]
    Buffered {
        stdout: String,
        stderr: String,
        /// #736 (d): whether this capture is the interactive pane or a byte-parity check of the
        /// CLI. Explicit rather than implied by the arm, because `capture` is ALSO how the tests
        /// assert the CLI's own full-list rules — inferring the mode from the sink would make the
        /// pane's page-of-20 the behaviour those parity checks observe, and they would have to be
        /// weakened to accommodate it.
        in_session: bool,
    },
}

impl Streams {
    /// Whether this run is the in-session surface (#736 d).
    ///
    /// The two surfaces differ in what they DEFAULT to, not in what they can do. A terminal keeps
    /// the importer's full list — a pipe or a script must be able to enumerate everything — while
    /// the in-session pane is a view a human reads, so it narrows to the current project, holds one
    /// page, and collapses the projects nobody opens. The arm, not a flag, is what tells them
    /// apart, so `/takeover` and `jack takeover` can never disagree about which mode is in play.
    fn in_session(&self) -> bool {
        match self {
            Self::Stdio => false,
            #[cfg(any(test, feature = "tui"))]
            Self::Buffered { in_session, .. } => *in_session,
        }
    }

    /// A value a caller acts on (§3.3) — one line, no trailing newline in the argument.
    fn out(&mut self, line: &str) {
        match self {
            Self::Stdio => println!("{line}"),
            #[cfg(any(test, feature = "tui"))]
            Self::Buffered { stdout, .. } => {
                stdout.push_str(line);
                stdout.push('\n');
            }
        }
    }

    /// A diagnostic (§3.3).
    fn err(&mut self, line: &str) {
        match self {
            Self::Stdio => eprintln!("{line}"),
            #[cfg(any(test, feature = "tui"))]
            Self::Buffered { stderr, .. } => {
                stderr.push_str(line);
                stderr.push('\n');
            }
        }
    }
}

/// Whether a verb succeeded — the shape [`run`] maps to a process exit code (§3.3).
///
/// An internal enum rather than `std::process::ExitCode` because `ExitCode` implements neither
/// `PartialEq` nor `Debug`, so a capture cannot report "this run would have failed" from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    /// Exit 0 — including the findings that are not failures (an empty source, nothing to import).
    Ok,
    /// Exit 1 — the action failed or a write was refused, with stdout left empty.
    Failed,
}

impl Outcome {
    fn code(self) -> std::process::ExitCode {
        match self {
            Self::Ok => std::process::ExitCode::SUCCESS,
            Self::Failed => std::process::ExitCode::from(1),
        }
    }
}

/// Run `takeover` and map the outcome to an exit code (§3.3).
pub fn run(args: &TakeoverArgs) -> std::process::ExitCode {
    let mut streams = Streams::Stdio;
    dispatch(args, &mut streams).code()
}

/// Run `takeover` with both streams captured, returning what was written (#587).
///
/// This is the in-session entry point. It shares [`dispatch`] with [`run`]; the ONLY difference
/// between the two surfaces is which [`Streams`] arm is installed, so a `/takeover detect` renders
/// through the same `streams.out`/`streams.err` calls `jack takeover detect` does. The CLI arm is
/// `println!`/`eprintln!` on that same `&str`, which is why the seam is the whole mechanism.
// gated: the in-session surface is the only caller, and a default-feature build has none —
// `-D warnings` refuses a dead function. `test` keeps the stream-placement checks below.
#[cfg(any(test, feature = "tui"))]
#[must_use]
pub fn capture(args: &TakeoverArgs) -> Capture {
    capture_with(args, true)
}

/// [`capture`] with the surface chosen explicitly (#736 d).
///
/// `in_session` is what separates the two views: the pane narrows to the current project, holds one
/// page and collapses automated projects, while the CLI lists every row. The parity tests assert the
/// CLI's own rules (`every_session_is_listed_without_a_limit`), so they drive this with `false`
/// rather than inheriting the pane's defaults — otherwise a default aimed at a human reader would
/// quietly become the contract those checks hold the binary to.
#[cfg(any(test, feature = "tui"))]
#[must_use]
fn capture_with(args: &TakeoverArgs, in_session: bool) -> Capture {
    let mut streams = Streams::Buffered {
        stdout: String::new(),
        stderr: String::new(),
        in_session,
    };
    let outcome = dispatch(args, &mut streams);
    let Streams::Buffered { stdout, stderr, .. } = streams else {
        // `capture` constructed the buffered arm two lines up and nothing can change it.
        unreachable!("capture always installs the buffered sink")
    };
    Capture {
        stdout,
        stderr,
        failed: outcome == Outcome::Failed,
    }
}

/// A captured `takeover` run (#587).
#[cfg(any(test, feature = "tui"))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capture {
    /// The values a caller acts on — what the CLI would have put on stdout.
    pub stdout: String,
    /// The diagnostics — what the CLI would have put on stderr.
    pub stderr: String,
    /// Whether the run would have exited non-zero.
    pub failed: bool,
}

#[cfg(any(test, feature = "tui"))]
impl Capture {
    /// The transcript text for the in-session surface: the rows, then the diagnostics.
    ///
    /// Diagnostics follow the rows because that is the order the CLI's own streams settle in, and
    /// they are kept rather than dropped: "nothing to import", "dry run", and the refusal reasons
    /// are the lines that tell the operator what happened when nothing was printed.
    #[must_use]
    pub fn transcript(&self) -> String {
        let mut text = self.stdout.clone();
        text.push_str(&self.stderr);
        text
    }
}

/// The shared verb dispatch both surfaces run (#587).
fn dispatch(args: &TakeoverArgs, streams: &mut Streams) -> Outcome {
    match &args.command {
        TakeoverCommand::Detect(a) => run_detect(a, streams),
        TakeoverCommand::Config(a) => run_config(a, streams),
        TakeoverCommand::Session(a) => run_session(a, streams),
        TakeoverCommand::Plugins(a) => run_plugins(a, streams),
        TakeoverCommand::Merge(a) => run_merge(a, streams),
    }
}

fn fail(message: &str, streams: &mut Streams) -> Outcome {
    // Diagnostics to stderr only; stdout stays empty (§3.3).
    streams.err(&format!("takeover: {message}"));
    Outcome::Failed
}

/// Resolve a source root AND check it is readable, naming the path that was RESOLVED (#736 note h).
///
/// The in-session command has no shell, so an operator's `--root ~/…` used to reach the importer
/// unexpanded and fail as `source root ~/… is missing or unreadable` — an error that echoed the
/// caller's own shorthand back instead of saying where the importer actually looked.
/// Resolution (which expands `~`/`$HOME`) therefore happens in one place, and the failure names
/// the resolved path plus the rule that produced it.
///
/// # Errors
///
/// The resolution message itself, or a message naming the resolved path when it is unreadable.
fn resolved_root(override_dir: Option<&Path>) -> Result<source::SourceRoot, String> {
    let root = source::resolve(override_dir)?;
    if !source::is_readable_dir(&root.path) {
        return Err(format!(
            "source root {} is missing or unreadable (from {})",
            root.path.display(),
            root.origin.label()
        ));
    }
    Ok(root)
}

/// Find a session by id under `root`, then under the other default layout under `$HOME` (#736 g).
///
/// The operator runs the renamed layout while a hand-passed id can sit under either, so a search
/// that stops at the resolved root reports "not found" about a session that does exist one
/// directory over. The primary root's entries are passed IN so it is never scanned twice; only a
/// miss costs a second walk, and each other root is walked once. The companion root is returned
/// with the entry so the caller can say where the id was found.
///
/// `others` is a parameter rather than a call to [`source::other_default_roots`] inside: a test
/// must be able to hand it two synthetic roots, because the env-derived list would make every
/// test of this function walk the operator's REAL home directory.
///
/// # Errors
///
/// A message listing EVERY root searched and naming `--root`, so the operator can act on it.
fn find_session(
    root: &source::SourceRoot,
    entries: Vec<session::SessionEntry>,
    id: &str,
    others: &[source::SourceRoot],
) -> Result<(session::SessionEntry, source::SourceRoot), String> {
    let mut searched = vec![root.path.clone()];
    if let Some(found) = entries.into_iter().find(|e| e.id == id) {
        return Ok((found, root.clone()));
    }
    for other in others {
        if let Some(found) = session::scan(&other.path).into_iter().find(|e| e.id == id) {
            return Ok((found, other.clone()));
        }
        searched.push(other.path.clone());
    }
    let mut message = format!("no session with id {id}; searched:");
    for path in &searched {
        message.push_str(&format!("\n  {}", path.display()));
    }
    message.push_str("\npass --root DIR to search another install");
    Err(message)
}

/// Say WHERE an id was found when it was not the root the run resolved (#736 g).
///
/// Silent when the id came from the expected root: a note on every import would be noise. It goes
/// to the diagnostics stream (§3.3) because it describes the search, not the values a caller acts
/// on — the resume line on stdout is still the only thing a script parses.
fn note_other_root(
    found_under: &source::SourceRoot,
    resolved: &source::SourceRoot,
    id: &str,
    streams: &mut Streams,
) {
    if found_under.path != resolved.path {
        streams.err(&format!(
            "takeover: {id} is under {}, not {} (found by searching the other default layout)",
            found_under.path.display(),
            resolved.path.display()
        ));
    }
}

/// `detect` — everything a caller needs to choose its next command (§3.2).
fn run_detect(args: &DetectArgs, streams: &mut Streams) -> Outcome {
    let root = match resolved_root(args.root.as_deref()) {
        Ok(root) => root,
        Err(e) => return fail(&e, streams),
    };
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e, streams),
    };
    streams.out(&format!(
        "source root: {} (from {})",
        root.path.display(),
        root.origin.label()
    ));
    streams.out(&format!("jack home:   {}", home.display()));
    streams.out("categories:");
    for (label, count) in config_import::counts(&root.path) {
        streams.out(&format!("  {label:<9} {count}"));
    }
    let entries = session::scan(&root.path);
    streams.out(&format!("sessions: {}", entries.len()));
    let in_session = streams.in_session();
    emit_session_rows(
        &entries,
        &home,
        args.limit,
        "  ",
        std::env::current_dir().ok().as_deref(),
        in_session,
        args.all_projects,
        streams,
    );
    Outcome::Ok
}

/// How many rows a default in-session listing shows (#736 d).
///
/// A page, because the operator's tree holds thousands of transcripts and a pane is a view, not an
/// export. `--limit N` asks for a different number; the CLI's own default stays "every row".
const IN_SESSION_PAGE: usize = 20;

/// Whether a recorded cwd belongs to a tooling-owned ("automated") project (#736 d).
///
/// An automated project — a memory plugin's observer transcripts, a worktree under a dot-directory —
/// files its sessions under a hidden path component the operator never browses. Measured on the
/// reporting operator's tree: all 3690 automated sessions sat under a hidden component and no
/// operator project did, so this rule separates them without a per-plugin name list to maintain.
#[must_use]
fn is_automated_cwd(cwd: &Path) -> bool {
    cwd.components().any(|part| match part {
        std::path::Component::Normal(name) => name
            .to_str()
            .is_some_and(|s| s.len() > 1 && s.starts_with('.')),
        _ => false,
    })
}

/// The label a row falls back to when its transcript carries no title (#736 item 5).
///
/// The operator's paste showed `-` in the name column for nearly every row, which says nothing
/// about which project a session belongs to. The project the transcript was filed under is known
/// without reading further, so it is what an unnamed row shows.
fn project_label(entry: &session::SessionEntry) -> String {
    entry
        .recorded_cwd
        .as_ref()
        .and_then(|cwd| cwd.file_name())
        .and_then(|name| name.to_str())
        .map_or_else(|| entry.source_slug.clone(), |name| name.to_string())
}

/// One session row, on its own line (#736 item c): the columns both surfaces draw.
fn emit_row(indent: &str, entry: &session::SessionEntry, home: &Path, streams: &mut Streams) {
    let mut probe = entry.clone();
    // A summary read, not a full scan: a real tree holds thousands of transcripts (§3.2).
    let _ = session::inspect_bounded(&mut probe, Some(session::SUMMARY_RECORDS));
    let name = probe
        .name
        .as_deref()
        .map_or_else(|| project_label(&probe), |n| session::elide(n, 30));
    let cwd = probe
        .recorded_cwd
        .as_ref()
        .map_or_else(|| "(no cwd)".to_string(), |c| c.display().to_string());
    let held = if session::held_under(home, &probe.id).is_some() {
        " [held]"
    } else {
        ""
    };
    streams.out(&format!(
        "{indent}{:<38} {:<30} {:<16} {:>9}  {cwd}{held}",
        probe.id,
        name,
        session::format_modified(probe.modified),
        session::human_bytes(probe.size)
    ));
}

/// The session rows `detect` and `session list` show (§589), in one of two VIEWS (#736 d).
///
/// One function, not two. The two verbs used to render different tables from the same data — `detect`
/// printed `id size new|held cwd` and capped at 20 behind `… N more`, `list` printed
/// `id started bytes cwd` — so an operator comparing them had to work out which column meant what,
/// and the cap made the 21st session unreachable from the only command that lists it.
///
/// **The CLI view** (`in_session` false) keeps all of that: newest first, every row, truncation only
/// when the caller asked for a number. The CLI is a pipe a script reads, so a list that silently
/// hides rows stays the bug §589 fixed.
///
/// **The in-session view** is a pane a human reads, so it narrows by default: the CURRENT project
/// (`current`, cwd-matched), one [`IN_SESSION_PAGE`], one row per line, and the automated projects
/// collapsed into a count line. `--all-projects` widens it and `--limit N` changes the page. Both
/// views share [`emit_row`], so a row cannot render differently between them.
///
/// The classification costs one inspection per PROJECT rather than per session: the transcripts are
/// already newest-first, so the first entry seen for a slug is inspected and its recorded cwd decides
/// the project. On a 4000-transcript tree that is a handful of reads, not thousands — the reason the
/// operator's earlier listing was slow.
#[allow(clippy::too_many_arguments)]
fn emit_session_rows(
    entries: &[session::SessionEntry],
    home: &Path,
    limit: Option<usize>,
    indent: &str,
    current: Option<&Path>,
    in_session: bool,
    all_projects: bool,
    streams: &mut Streams,
) {
    let mut rows = entries.to_vec();
    session::sort_newest_first(&mut rows);

    if !in_session {
        let shown = limit.map_or(rows.len(), |n| n.min(rows.len()));
        streams.out(&format!(
            "{indent}{:<38} {:<30} {:<16} {:>9}  cwd",
            "id", "name", "modified", "size"
        ));
        for entry in rows.iter().take(shown) {
            emit_row(indent, entry, home, streams);
        }
        if shown < rows.len() {
            // Reachable, not a dead end: the default is every row, so this only appears when the
            // caller asked for a limit and says how to lift it.
            streams.out(&format!(
                "{indent}… {} more (omit --limit to list every session)",
                rows.len() - shown
            ));
        }
        return;
    }

    // #736 (d): one project row per slug, in newest-first order, classified by its newest session.
    let mut projects: Vec<(String, Option<PathBuf>)> = Vec::new();
    for entry in &rows {
        if projects.iter().any(|(slug, _)| slug == &entry.source_slug) {
            continue;
        }
        let mut probe = entry.clone();
        let _ = session::inspect_bounded(&mut probe, Some(session::SUMMARY_RECORDS));
        projects.push((entry.source_slug.clone(), probe.recorded_cwd));
    }
    let automated: Vec<String> = projects
        .iter()
        .filter(|(_, cwd)| cwd.as_deref().is_some_and(is_automated_cwd))
        .map(|(slug, _)| slug.clone())
        .collect();
    let automated_sessions = rows
        .iter()
        .filter(|e| automated.contains(&e.source_slug))
        .count();

    let current_slug = current.map(jack_core::session::project_slug);
    let mut kept: Vec<String> = Vec::new();
    let mut narrowed = false;
    if all_projects {
        for (slug, _) in &projects {
            if !automated.contains(slug) {
                kept.push(slug.clone());
            }
        }
    } else if let Some(slug) = current_slug.filter(|s| projects.iter().any(|(p, _)| p == s)) {
        let where_ = projects
            .iter()
            .find(|(p, _)| p == &slug)
            .and_then(|(_, cwd)| cwd.as_deref())
            .map_or_else(|| slug.clone(), |c| c.display().to_string());
        streams.out(&format!(
            "{indent}current project: {where_} (pass --all-projects to widen)"
        ));
        kept.push(slug);
        narrowed = true;
    } else {
        // Nothing filed under this cwd: still answer with something reachable rather than a dead
        // end, and say what was not found.
        for (slug, _) in &projects {
            if !automated.contains(slug) {
                kept.push(slug.clone());
            }
        }
        streams.out(&format!(
            "{indent}no sessions for this project (pass --all-projects to widen)"
        ));
    }

    let visible: Vec<&session::SessionEntry> = rows
        .iter()
        .filter(|e| kept.contains(&e.source_slug))
        .collect();
    if visible.is_empty() {
        streams.out(&format!("{indent}no sessions to show"));
    } else {
        let page = limit.unwrap_or(IN_SESSION_PAGE);
        streams.out(&format!(
            "{indent}{:<38} {:<30} {:<16} {:>9}  cwd",
            "id", "name", "modified", "size"
        ));
        let shown = page.min(visible.len());
        for &entry in visible.iter().take(shown) {
            emit_row(indent, entry, home, streams);
        }
        if shown < visible.len() {
            streams.out(&format!(
                "{indent}… {} more (pass --limit N to see more)",
                visible.len() - shown
            ));
        }
    }

    if narrowed {
        let others = projects
            .iter()
            .filter(|(slug, _)| !kept.contains(slug) && !automated.contains(slug))
            .count();
        if others > 0 {
            streams.out(&format!(
                "{indent}… {others} other projects (pass --all-projects to list)"
            ));
        }
    }
    if !automated.is_empty() {
        streams.out(&format!(
            "{indent}… {automated_sessions} automated sessions in {} projects collapsed \
(pass --all-projects to include)",
            automated.len()
        ));
    }
}

/// `config` (§5.1).
fn run_config(args: &ConfigArgs, streams: &mut Streams) -> Outcome {
    let scope = if args.project_only {
        Scope::ProjectOnly
    } else if args.global_only {
        Scope::GlobalOnly
    } else {
        Scope::Both
    };
    let root = match resolved_root(args.root.as_deref()) {
        Ok(root) => root,
        Err(e) => return fail(&e, streams),
    };
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e, streams),
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            return fail(
                &format!("cannot determine the current directory: {e}"),
                streams,
            )
        }
    };
    let mut report =
        match config_import::run(&root.path, &home, &cwd, scope, args.dry_run, args.force) {
            Ok(report) => report,
            Err(e) => return fail(&e, streams),
        };

    // #759: the copy lands the source bytes; this pass makes them a Jack install. It runs AFTER the
    // copy because it edits what the copy wrote, and BEFORE the report is rendered so its rows sort
    // into the same grouped list the operator already reads.
    let src_project = config_import::project_source_root(&cwd);
    let mut targets: Vec<(PathBuf, Layer)> = Vec::new();
    if scope.global() {
        targets.push((home.clone(), Layer::User));
    }
    // The project destination is the SAME directory as the config home when the run happens in
    // `$HOME`; the copy skips that case, so this pass must skip it too or every project-layer row
    // would appear twice.
    if scope.project()
        && src_project.is_some()
        && cwd.join(jack_config::PROJECT_SETTINGS_DIR) != home
    {
        targets.push((cwd.join(jack_config::PROJECT_SETTINGS_DIR), Layer::Project));
    }
    // A library clash is a finding about the operator's tree, not a reason to lose the whole run's
    // report, so an adoption error is reported and the copy's rows still print.
    let snapshot = match adopt::run(
        &root.path,
        src_project.as_deref(),
        &home,
        &cwd,
        &targets,
        args.dry_run,
        args.force,
    ) {
        Ok(adoption) => {
            // Read the snapshot BEFORE absorbing: `absorb` consumes the pass to move its rows into
            // the run's report, so taking the field afterwards asks for a moved value.
            let snapshot = adoption.snapshot.clone();
            adoption.absorb(&mut report);
            snapshot
        }
        Err(e) => {
            streams.err(&format!("takeover: adoption pass did not complete: {e}"));
            None
        }
    };
    let outcome = emit(&report, args.dry_run, streams);
    if let Some(snap) = snapshot {
        // stderr, not a report row: a snapshot exists only on a real run, and a stdout row would
        // make the dry and real reports differ in length (spec §11.1(3)).
        streams.err(&format!(
            "takeover: adopted files snapshotted to {}",
            snap.display()
        ));
    }
    // #739: the report says what was COPIED; the operator still cannot see what that becomes once
    // the loaders read it — a skill imported as `user` is only user-wide if the user layer is the
    // one that wins it. So a successful real import in the SESSION ends with the same per-source
    // counts the `/skills` listing prints, from the same `assets::rows_for` — one rule, two
    // surfaces. A dry run printed nothing to disk, so counting what is loaded now would describe a
    // tree the run never touched; it is left off rather than shown out of date.
    //
    // The CLI arm does NOT print these, and that is load-bearing rather than an omission. Spec
    // §11.1(3) says the dry run and the real run "enumerate the same items", which
    // `takeover_558` asserts by comparing their row COUNTS; four trailing counts on the real run
    // alone made the two reports differ in length by exactly those lines. The counts are also
    // derivable from the rows already printed — every row names its destination path, which
    // carries the layer — so the CLI loses no information by keeping stdout to the item list.
    if outcome == Outcome::Ok && !args.dry_run && streams.in_session() {
        for kind in [
            crate::assets::Kind::Agents,
            crate::assets::Kind::Skills,
            crate::assets::Kind::Commands,
            crate::assets::Kind::Hooks,
        ] {
            let rows = crate::assets::rows_for(kind, &home, &cwd, &[]);
            streams.out(&crate::assets::summary_line(kind, &rows));
        }
    }
    outcome
}

/// `merge` — the re-takeover pipeline (#793).
///
/// Stages 0-4 (preconditions, detect, merge, adopt, review) always run: a flag-off `--dry-run` still
/// prints the whole plan, so the flag gates the WRITE and never the analysis. A real run with the flag
/// off therefore refuses, naming it — a merge must not silently become the operator's `config`.
///
/// The conflicts go to the live resolver only when a model is configured; a run with none still
/// plans, and every conflict stays unapplied and reported rather than guessed.
fn run_merge(args: &MergeArgs, streams: &mut Streams) -> Outcome {
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            return fail(
                &format!("cannot determine the current directory: {e}"),
                streams,
            )
        }
    };
    // `--rollback` is the undo of the last real run: restore one snapshot and stop. It needs no
    // plan, and it works even when the merge would now refuse (an emptied plugin is exactly when it
    // is wanted).
    if args.rollback {
        let Some(snap) = merge::newest_snapshot(&cwd) else {
            return fail(
                &format!(
                    "no merge snapshot under {}/{}/",
                    jack_config::PROJECT_SETTINGS_DIR,
                    cwd.display()
                ),
                streams,
            );
        };
        return match merge::rollback(&snap) {
            Ok(plugin) => {
                streams.out(&format!(
                    "restored {} from {}",
                    plugin.display(),
                    snap.display()
                ));
                Outcome::Ok
            }
            Err(e) => fail(&e, streams),
        };
    }

    // Stage 0: refuse BEFORE any walk, so a repository with no adopted plugin is one sentence.
    let plugin = match merge::require_plugin(&cwd) {
        Ok(plugin) => plugin,
        Err(e) => return fail(&e, streams),
    };
    let accept = match merge::Accept::parse(&args.accept) {
        Ok(accept) => accept,
        Err(e) => return fail(&e, streams),
    };
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e, streams),
    };

    // The session is optional, so its root is resolved only when one was asked for: a project whose
    // install is gone (or a plain `--dry-run` with no `--session`) must not fail on the lookup.
    let evidence =
        args.session
            .as_deref()
            .and_then(|id| match resolved_root(args.root.as_deref()) {
                Ok(root) => {
                    let found = merge::evidence(&root.path, id);
                    if found.is_none() {
                        streams.err(&format!(
                        "takeover: session {id} not found under {} — the resolver runs without it",
                        root.path.display()
                    ));
                    }
                    found
                }
                Err(e) => {
                    streams.err(&format!(
                        "takeover: {e}; the resolver runs without a session"
                    ));
                    None
                }
            });

    #[cfg(feature = "live-transport")]
    let live = merge::LiveResolver::from_env();
    #[cfg(not(feature = "live-transport"))]
    let live: Result<merge::NoResolver, String> =
        Err("this build has no live transport".to_string());
    let resolver: &dyn merge::Resolver = match &live {
        Ok(resolver) => resolver,
        Err(why) => {
            streams.err(&format!(
                "takeover: no resolver armed ({why}); conflicting sections stay unapplied"
            ));
            &merge::NoResolver
        }
    };

    let stage = merge::Stage {
        project: &cwd,
        jack_home: &home,
        resolver,
        evidence: evidence.as_deref(),
        accept: &accept,
    };
    let mut plan = match merge::plan(&stage, &plugin) {
        Ok(plan) => plan,
        Err(e) => return fail(&e, streams),
    };
    let manifest_now = args.dry_run || !merge::armed();
    if let Err(e) = merge::ensure_manifest(&plugin, manifest_now, &mut plan.notes) {
        return fail(&e, streams);
    }

    for line in plan.render(args.dry_run) {
        streams.out(&line);
    }
    // The counts line is a value a script reads, so it goes to stdout in both modes (§3.3).
    streams.out(&plan.summary());

    if args.dry_run {
        return Outcome::Ok;
    }
    if !merge::armed() {
        streams.out(&format!(
            "nothing written: the merge needs {}=1 (or --dry-run for the plan alone)",
            merge::AGENTIC_KEYS[0]
        ));
        return Outcome::Ok;
    }

    // Stage 5: the snapshot precedes the first write, so a wrong merge is one `mv` from undone.
    // `snapshot`/`newest_snapshot` locate `.jack` themselves, so they take the PROJECT ROOT.
    match merge::snapshot(&cwd, &plugin) {
        Ok(snap) => streams.err(&format!(
            "takeover: merged plugin snapshotted to {} (rollback: `jack takeover merge --rollback`)",
            snap.display()
        )),
        Err(e) => {
            streams.err(&format!(
                "takeover: snapshot failed, writing anyway: {e}"
            ));
        }
    }

    let base_root = cwd
        .join(jack_config::PROJECT_SETTINGS_DIR)
        .join(merge::BASE_DIR);
    // Writes and base settles are counted apart: a settle changes no agent, so folding it into the
    // "written" number would overstate what the run did to the plugin.
    let (mut applied, mut settled) = (0usize, 0usize);
    for item in &plan.items {
        // A skipped item with no base to settle is nothing to do; anything else is a write or a
        // base settle.
        if !item.outcome.writes() && item.base_text.is_empty() {
            continue;
        }
        match merge::apply_item(&plugin, &base_root, item) {
            Ok(()) if item.outcome.writes() => applied += 1,
            Ok(()) => settled += 1,
            Err(e) => streams.err(&format!("takeover: {}: {e}", item.name)),
        }
    }
    streams.out(&format!(
        "{applied} item(s) written, {settled} base(s) settled"
    ));

    // Stage 6: the session LAST, so the conversation lands on the merged items rather than being
    // overtaken by them. Only when one was named; a failure here does not undo the merge that just
    // landed, so it is reported and the run still succeeds.
    if let Some(id) = args.session.as_deref() {
        if session_import(args.root.as_deref(), id, false, false, streams) == Outcome::Failed {
            streams.err("takeover: the session import failed; the merged items are in place");
        }
    }
    Outcome::Ok
}

/// `session <uuid|latest|list|info>` (§5.2, §5.3).
fn run_session(args: &SessionArgs, streams: &mut Streams) -> Outcome {
    // `--limit` truncates a LISTING. Accepting it on `info` or an import would silently do nothing,
    // which reads as "the flag worked and there was one row" — so it is refused instead (§589).
    if args.limit.is_some() && args.verb.as_deref() != Some("list") {
        return fail("--limit applies to `session list` only", streams);
    }
    match (args.verb.as_deref(), args.uuid.as_deref()) {
        (Some("list"), None) => {
            session_list(args.root.as_deref(), args.limit, args.all_projects, streams)
        }
        (Some("info"), Some(uuid)) => session_info(args.root.as_deref(), uuid, streams),
        // A verb with a missing argument, or a verb with a stray positional.
        (Some("list"), Some(_)) => fail("usage: takeover session list", streams),
        (Some("info"), None) => fail("usage: takeover session info <uuid>", streams),
        // #589: a bare `session` is the interactive picker when stdout is a TTY, and the plain
        // list otherwise — the same rows either way, never a dead end.
        (None, None) => session_pick(args.root.as_deref(), streams),
        // `latest` and a bare id both import; neither takes a second positional.
        (Some(target), None) => session_import(
            args.root.as_deref(),
            target,
            args.dry_run,
            args.force,
            streams,
        ),
        // A session id followed by another token: a usage error that writes nothing.
        _ => fail("usage: takeover session <uuid|latest|list|info>", streams),
    }
}

/// #589: a bare `takeover session` — the interactive picker on a TTY, the plain list otherwise.
///
/// The degrade is the SAME [`session_list`] the explicit verb runs, so a non-TTY caller (a pipe, a
/// script, `--json`'s future) sees every row and there is exactly one listing format to trust.
fn session_pick(root_arg: Option<&Path>, streams: &mut Streams) -> Outcome {
    #[cfg(feature = "tui")]
    {
        use std::io::IsTerminal as _;
        if std::io::stdout().is_terminal() {
            // #757: the standalone `jack takeover session` keeps its documented whole-install
            // reach (its spec is "pick anything in the source install"); only the IN-SESSION
            // overlay narrows to a project, because only there is there a project to narrow to.
            let rows = match picker_rows(root_arg, true, None) {
                Ok(rows) => rows,
                Err(e) => return fail(&e, streams),
            };
            if rows.is_empty() {
                // An empty source is a finding, not a failure (§3.3).
                streams.out("no sessions found in the source install");
                return Outcome::Ok;
            }
            // #896: the picker deletes in place and stays up, so the files are removed here rather
            // than by ending the loop. The rows come from the SOURCE tree (no `jack-user` process
            // of ours holds them), so the removal is by path: the transcript plus the sidecars that
            // sit beside it, found from a fresh scan of the same whole-install root the rows came
            // from.
            let root = match resolved_root(root_arg) {
                Ok(root) => root,
                Err(e) => return fail(&e, streams),
            };
            let paths: std::collections::HashMap<String, std::path::PathBuf> =
                session::scan(&root.path)
                    .into_iter()
                    .map(|entry| (entry.id, entry.path))
                    .collect();
            return match jack_tui::session_picker::run_with(rows, |id| {
                let Some(path) = paths.get(id) else {
                    return Err(format!("no transcript for {id}"));
                };
                session::delete_files(path).map_err(|err| err.to_string())
            }) {
                jack_tui::SessionChoice::Import { id } => {
                    session_import(root_arg, &id, false, false, streams)
                }
                jack_tui::SessionChoice::Cancel => Outcome::Ok,
                // Unreachable here: this picker is built in Import mode, which never resolves to
                // `Resume`, and a `Delete` is performed by `run_with` and never ends the loop. The
                // arms exist because the enum is shared with `/resume` (#693), and a wildcard
                // would silently swallow a future variant instead of failing to compile.
                jack_tui::SessionChoice::Resume { .. } => Outcome::Ok,
                jack_tui::SessionChoice::Delete { .. } => Outcome::Ok,
            };
        }
    }
    // Not a TTY, or a build without the terminal stack: the plain list, every row, no cap.
    session_list(root_arg, None, false, streams)
}

/// Build the interactive picker's rows (#589), newest first, from the same bounded summary read
/// the listing does — so a row in the picker and the same row in `session list` carry identical
/// name, size, time and `[held]` state.
///
/// Gated on `tui`: the rows are a `jack_tui` type and the only caller is the picker path, so a
/// default build would otherwise carry a dead public function (`-D warnings` refuses it).
#[cfg(feature = "tui")]
pub fn picker_rows(
    root_arg: Option<&Path>,
    all_projects: bool,
    cwd: Option<&Path>,
) -> Result<Vec<jack_tui::SessionRow>, String> {
    let root = resolved_root(root_arg)?;
    let home = source::destination_home()?;
    let mut entries = session::scan(&root.path);
    session::sort_newest_first(&mut entries);
    // #757 item 2: the picker lists THIS project's sessions, newest first -- the operator raised
    // it from inside a project and the whole-install listing is thousands of an observer plugin's
    // transcripts. `--all-projects` is the documented way back out.
    //
    // Strict, not best-effort: when this project has nothing filed, the picker is EMPTY and the
    // caller says so by name (`picker_empty_message`). Silently widening to every project would
    // answer a different question than the one asked, and the operator would import a transcript
    // from the wrong tree without being told.
    if !all_projects {
        if let Some(cwd) = cwd {
            let slug = jack_core::session::project_slug(cwd);
            let scoped: Vec<session::SessionEntry> = entries
                .iter()
                .filter(|e| e.source_slug == slug)
                .cloned()
                .collect();
            entries = scoped;
        }
    }
    let mut rows = Vec::with_capacity(entries.len());
    for entry in &entries {
        let mut probe = entry.clone();
        // A summary read, never a full scan: a real tree holds thousands of transcripts (§3.2).
        let _ = session::inspect_bounded(&mut probe, Some(session::SUMMARY_RECORDS));
        rows.push(jack_tui::SessionRow {
            id: probe.id.clone(),
            // The name goes in WHOLE. `lines_with_cursor` elides it to the column on the way to
            // the screen, so cutting it here too would leave the picker holding an already-short
            // name: the detail view prints `row.name`, and the filter matches on it, so a cut
            // taken at this point caps what both can ever see.
            name: probe
                .name
                .as_deref()
                .map_or_else(|| "-".to_string(), str::to_string),
            cwd: probe
                .recorded_cwd
                .as_ref()
                .map_or_else(|| "(no cwd)".to_string(), |c| c.display().to_string()),
            size: session::human_bytes(probe.size),
            modified: session::format_modified(probe.modified),
            records: probe.records,
            first_ts: probe.first_ts.clone(),
            last_ts: probe.last_ts.clone(),
            imported: session::held_under(&home, &probe.id).is_some(),
            // #753: an import row is a transcript in ANOTHER install's tree, so no process of
            // ours can hold it. The marker is a fact about THIS store's sessions, and asserting
            // `None` here is stating that, not omitting it.
            in_use: None,
        });
    }
    Ok(rows)
}

/// The sentence a picker with nothing to show says (#757 item 3).
///
/// The operator's report was `/takeover session — cancelled` arriving the instant the picker
/// opened, which names the wrong cause: a picker that never had a row to offer was not cancelled
/// by anyone. With project scoping (#757 item 2) the honest case is common -- a project with no
/// transcripts filed under it in the source install -- so it must say which project, which root,
/// and how to widen. `--all-projects` is the real flag, not the issue's shorthand `--all`.
#[cfg(feature = "tui")]
#[must_use]
pub fn picker_empty_message(
    root_arg: Option<&Path>,
    all_projects: bool,
    cwd: Option<&Path>,
) -> String {
    let root = resolved_root(root_arg).map_or_else(
        |_| "the source install".to_string(),
        |r| r.path.display().to_string(),
    );
    match (all_projects, cwd) {
        (false, Some(cwd)) => format!(
            "no sessions found for {} in {root}; /takeover session --all-projects to see every \
             project",
            jack_core::session::project_slug(cwd)
        ),
        _ => format!("no sessions found in {root}"),
    }
}

/// Build the **`/resume`** picker's rows (#693 §6.2), newest first, from THIS folder's own
/// session store — not from another install's tree.
///
/// [`picker_rows`] answers "what can I import from the upstream CLI"; this answers "what have I
/// already got here", and the two must never share a source. Resume is scoped to the store that
/// `--resume` and `--continue` already read (§6.2 scoping), so a row offered here is a session
/// `jack --resume <id>` would find from this directory.
///
/// The name, size, time and record count come from the same bounded summary read the listing does,
/// so a row in the picker and the same row in `session list` cannot disagree. When the transcript
/// carries no `/rename` title the name falls back to the session's first user prompt — the
/// operator's own words are the best label a session has — which is why the harvest, not this
/// function, decides it.
///
/// # Errors
///
/// A message when the store's project directory cannot be read.
#[cfg(feature = "tui")]
pub fn resume_rows(
    store: &jack_core::session::SessionStore,
    exclude: Option<&str>,
) -> Result<Vec<jack_tui::SessionRow>, String> {
    let dir = store.project_dir();
    let slug = jack_core::session::project_slug(store.cwd());
    let mut entries = session::scan_slug(&dir, &slug);
    // The session this terminal is ALREADY in is not past history: offering it would let
    // `/resume` "switch" to the session it is switching from, and an empty folder would then
    // look populated by its own blank transcript (gate109's `no past sessions here`).
    if let Some(current) = exclude {
        entries.retain(|entry| entry.id != current);
    }
    // Newest first by last activity: the session the operator was in a minute ago is the one they
    // usually want back, so it sits under the cursor by default (§6.2).
    session::sort_newest_first(&mut entries);
    let mut rows = Vec::with_capacity(entries.len());
    for entry in &entries {
        let mut probe = entry.clone();
        // A summary read, never a full scan: a session can hold hundreds of thousands of records.
        let _ = session::inspect_bounded(&mut probe, Some(session::SUMMARY_RECORDS));
        // #896: a transcript with no bytes (or no records at all) has nothing to resume, and a row
        // that resumes into nothing is the `(empty session)` noise this issue is about. Builds from
        // here no longer create one, but older stores hold them — skip rather than label them.
        if probe.size == 0 || probe.records == 0 {
            continue;
        }
        rows.push(jack_tui::SessionRow {
            id: probe.id.clone(),
            // Whole, as in `picker_rows`: the render elides to the column, and the detail view
            // prints and the filter matches on this same field.
            // #753: a transcript with no records (or no bytes) has nothing to resume, and the
            // bare `-` it used to print read as a broken name rather than an empty session. It
            // is LABELLED here rather than hidden: the file exists in the store, so hiding it
            // would be the same silent omission this issue is about — the operator sees the
            // session and sees why it is worth nothing.
            name: probe.name.as_deref().map_or_else(
                || {
                    if probe.records == 0 || probe.size == 0 {
                        "(empty session)".to_string()
                    } else {
                        "-".to_string()
                    }
                },
                str::to_string,
            ),
            // Every row here is the session's own store, so the cwd is the folder we are in. A
            // transcript that names a different one was resumed from elsewhere and is shown at
            // its own word rather than ours.
            cwd: probe.recorded_cwd.as_ref().map_or_else(
                || store.cwd().display().to_string(),
                |c| c.display().to_string(),
            ),
            size: session::human_bytes(probe.size),
            modified: session::format_modified(probe.modified),
            records: probe.records,
            first_ts: probe.first_ts.clone(),
            last_ts: probe.last_ts.clone(),
            imported: false,
            // #753: ask the LOCK, not a registry file — `holder_of` probes `flock` itself, so a
            // pid left behind by a crashed process reads as free while a live holder reads as in
            // use. Shown, never filtered: see `SessionRow::in_use`.
            in_use: store
                .holder_of(&probe.id)
                .map(|holder| format!("pid {} ({})", holder.pid, holder.since_hhmm())),
        });
    }
    Ok(rows)
}

/// Resolve `/resume <word>`'s argument to a session id in THIS folder's store (#693 §6.2).
///
/// An **id** is matched exactly when the store holds it — ids are opaque and a prefix match would
/// resume a session the operator did not name. Otherwise the word is matched **case-insensitively**
/// against the name this picker DISPLAYS, which is the harvested title elided to one row (a person
/// types what they can read off the row). A title elided past its visible length therefore has to
/// be typed as shown: the row is the surface, and a name matched in private would resume a session
/// whose row read differently.
///
/// `None` when nothing matches, which the caller renders as a refusal — never as a resume of
/// whichever session happened to be nearest.
// `tui`-gated like `resume_rows`: the ONLY caller is the interactive `/resume <id or name>`
// dispatch, which does not exist without the renderer. Ungated, the workspace clippy line
// (which enables only `jack-tui/tui`) sees it as dead code.
#[cfg(feature = "tui")]
#[must_use]
pub fn resume_target(store: &jack_core::session::SessionStore, word: &str) -> Option<String> {
    // #896: an id is matched exactly, but not when its transcript is empty — resuming one would
    // land the operator in a session the picker does not list.
    if store.exists(word) && !store.is_empty(word) {
        return Some(word.to_string());
    }
    let slug = jack_core::session::project_slug(store.cwd());
    let mut entries = session::scan_slug(&store.project_dir(), &slug);
    session::sort_newest_first(&mut entries);
    for entry in &mut entries {
        // A summary read, exactly as the picker's rows do, so the name resolved here is the name
        // that row showed.
        let _ = session::inspect_bounded(entry, Some(session::SUMMARY_RECORDS));
        if entry.records == 0 || entry.size == 0 {
            continue;
        }
        if entry
            .name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(word))
        {
            return Some(entry.id.clone());
        }
    }
    None
}

fn session_list(
    root_arg: Option<&Path>,
    limit: Option<usize>,
    all_projects: bool,
    streams: &mut Streams,
) -> Outcome {
    let root = match resolved_root(root_arg) {
        Ok(root) => root,
        Err(e) => return fail(&e, streams),
    };
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e, streams),
    };
    let entries = session::scan(&root.path);
    if entries.is_empty() {
        // An empty source is a finding, not a failure (§3.3).
        streams.out(&format!("no sessions found under {}", root.path.display()));
        return Outcome::Ok;
    }
    // §589 point 2: the same columns as `detect`, newest first, and every row unless `--limit` says
    // otherwise. One renderer serves both verbs so the two can no longer disagree.
    let in_session = streams.in_session();
    emit_session_rows(
        &entries,
        &home,
        limit,
        "",
        std::env::current_dir().ok().as_deref(),
        in_session,
        all_projects,
        streams,
    );
    Outcome::Ok
}

fn session_info(root_arg: Option<&Path>, uuid: &str, streams: &mut Streams) -> Outcome {
    let root = match resolved_root(root_arg) {
        Ok(root) => root,
        Err(e) => return fail(&e, streams),
    };
    let others = source::other_default_roots(&root.path);
    let (mut entry, found_under) =
        match find_session(&root, session::scan(&root.path), uuid, &others) {
            Ok(found) => found,
            Err(e) => return fail(&e, streams),
        };
    note_other_root(&found_under, &root, &entry.id, streams);
    if let Err(e) = session::inspect(&mut entry) {
        return fail(&format!("read {}: {e}", entry.path.display()), streams);
    }
    streams.out(&format!("id:       {}", entry.id));
    // §589: the name is the field a person actually picks a session by, so it leads the detail view
    // and says where it came from — a title the user typed and a first message are not the same
    // confidence, and `info` is where that distinction is worth stating.
    streams.out(&format!(
        "name:     {}",
        entry
            .name
            .as_deref()
            .map_or_else(|| "(none recorded)".to_string(), |n| n.to_string())
    ));
    streams.out(&format!("named by: {}", entry.name_source.unwrap_or("-")));
    streams.out(&format!("source:   {}", entry.path.display()));
    streams.out(&format!("slug:     {}", entry.source_slug));
    streams.out(&format!(
        "bytes:    {} ({})",
        entry.size,
        session::human_bytes(entry.size)
    ));
    streams.out(&format!(
        "modified: {}",
        session::format_modified(entry.modified)
    ));
    streams.out(&format!(
        "cwd:      {}",
        entry.recorded_cwd.as_ref().map_or_else(
            || "(none recorded)".to_string(),
            |c| c.display().to_string()
        )
    ));
    streams.out(&format!(
        "first:    {}",
        entry.first_ts.as_deref().unwrap_or("-")
    ));
    streams.out(&format!(
        "last:     {}",
        entry.last_ts.as_deref().unwrap_or("-")
    ));
    streams.out(&format!("records:  {}", entry.records));
    let mut kinds: Vec<(String, usize)> = entry.type_counts.into_iter().collect();
    kinds.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    streams.out("types:");
    for (kind, count) in kinds {
        streams.out(&format!("  {kind:<28} {count}"));
    }
    Outcome::Ok
}

fn session_import(
    root_arg: Option<&Path>,
    target: &str,
    dry_run: bool,
    force: bool,
    streams: &mut Streams,
) -> Outcome {
    let root = match resolved_root(root_arg) {
        Ok(root) => root,
        Err(e) => return fail(&e, streams),
    };
    let home = match source::destination_home() {
        Ok(home) => home,
        Err(e) => return fail(&e, streams),
    };
    let cwd = match std::env::current_dir() {
        Ok(cwd) => cwd,
        Err(e) => {
            return fail(
                &format!("cannot determine the current directory: {e}"),
                streams,
            )
        }
    };

    let entries = session::scan(&root.path);
    let entry = if target == "latest" {
        // `scan` already carries each transcript's mtime from its metadata, and `latest` ranks on
        // exactly that (§5.3) — so picking the newest needs NO content read. Inspecting every entry
        // first would read the whole `projects/` tree to answer a metadata question: the observed
        // install holds 3 959 transcripts, the largest 384 MB, so that is gigabytes for nothing.
        match session::latest(&entries) {
            Some(found) => {
                let mut chosen = found.clone();
                if let Err(err) = session::inspect(&mut chosen) {
                    return fail(&format!("read {}: {err}", chosen.path.display()), streams);
                }
                chosen
            }
            None => return fail("the source install holds no sessions", streams),
        }
    } else {
        let others = source::other_default_roots(&root.path);
        let (mut found, found_under) = match find_session(&root, entries, target, &others) {
            Ok(found) => found,
            Err(e) => return fail(&e, streams),
        };
        note_other_root(&found_under, &root, &found.id, streams);
        if let Err(err) = session::inspect(&mut found) {
            return fail(&format!("read {}: {err}", found.path.display()), streams);
        }
        found
    };

    let mut report = Report::default();
    let action = match session::import_one(&home, &entry, dry_run, force, &mut report) {
        Ok(action) => action,
        Err(e) => return fail(&e, streams),
    };
    if action == Action::Refused {
        for path in report.refused_paths() {
            streams.err(&format!(
                "takeover: refusing to overwrite {} (pass --force)",
                path.display()
            ));
        }
        return Outcome::Failed;
    }
    // The rows carry the run's tense (#736): `would create` under `--dry-run`, `created` when the
    // transcript was really copied. They stay on the diagnostics stream because §7's resume line
    // is the only value a caller parses from stdout.
    if let Some(header) = Report::header(dry_run) {
        streams.err(header);
    }
    for item in &report.items {
        streams.err(&item.row(dry_run));
    }
    // §7: the line goes to stdout, and only on success — a resume line printed beside an exit 1
    // would hand the caller a command that cannot work.
    if let Some(recorded) = entry.recorded_cwd.clone() {
        streams.out(&session::resume_line(&entry.id, &recorded, &cwd));
    } else {
        streams.err(&format!(
            "takeover: {} records no cwd; continue it from the directory it was run in",
            entry.id
        ));
    }
    Outcome::Ok
}

/// The plugin store for a takeover's scope, resolved the same way `plugin_cmd::scoped_store` does.
///
/// #329: `project` is `<cwd>/.jack`, which is the store the session load path ALSO reads as a root
/// when the cwd is that project — so an install here loads in this project's sessions and nowhere
/// else. Resolving the cwd once here, rather than taking a directory, keeps the two readers
/// agreeing; a takeover that ran from a different directory would otherwise pin into one project
/// while the operator believed it was another.
fn plugin_scope_store(scope: &str) -> Result<crate::plugin_install::Store, String> {
    match scope {
        "user" => Ok(crate::plugin_install::Store::at(
            &source::destination_home()?
        )),
        "project" => {
            let cwd = std::env::current_dir().map_err(|e| format!("no current directory: {e}"))?;
            Ok(crate::plugin_install::Store::at(
                &cwd.join(jack_config::PROJECT_SETTINGS_DIR),
            ))
        }
        other => Err(format!("unknown scope `{other}`: pass user or project")),
    }
}

/// `plugins` (#741) — list and install the source install's plugins.
///
/// The source's `installed_plugins.json` is the whole input; the installs go through the SAME
/// installer `jack plugin install <dir>` uses, so a plugin brought over here is pinned exactly as a
/// hand-run install would pin it. Nothing under the source root is written (§4).
fn run_plugins(args: &PluginsArgs, streams: &mut Streams) -> Outcome {
    let root = match resolved_root(args.root.as_deref()) {
        Ok(root) => root,
        Err(e) => return fail(&e, streams),
    };
    let recorded = match plugins::read_record(&root.path) {
        Ok(recorded) => recorded,
        Err(e) => return fail(&e, streams),
    };
    // An empty record is a finding, not a failure (§3.3): the operator's source install simply has
    // no plugins, and reporting it as an error would read as a broken importer.
    if recorded.is_empty() {
        streams.out(&format!(
            "source root: {} (from {})",
            root.path.display(),
            root.origin.label()
        ));
        streams.err(&format!(
            "takeover: the source install records no plugins ({} is absent or empty)",
            root.path
                .join("plugins")
                .join(plugins::RECORD_FILE)
                .display()
        ));
        return Outcome::Ok;
    }

    // #329: PROJECT by default. The adopted plugins belong to the migrated project, not to the
    // machine — a user-wide pin enlists every session, which is how one dependency-less plugin came
    // to fail a hook on every tool call everywhere. `--user` is the deliberate opt-out.
    let scope = if args.user { "user" } else { "project" };
    let store = match plugin_scope_store(scope) {
        Ok(store) => store,
        Err(e) => return fail(&e, streams),
    };
    streams.err(&format!(
        "takeover: installing plugins into the {scope} scope ({})",
        store.home().display()
    ));
    let plan = match plugins::plan(&recorded, &store, &args.only, args.force) {
        Ok(plan) => plan,
        Err(e) => return fail(&e, streams),
    };
    let run = plugins::apply(&store, &plan, args.dry_run);

    if let Some(header) = Report::header(args.dry_run) {
        streams.out(header);
    }
    for done in &run.done {
        streams.out(&plugins::row(done));
    }
    // The installer's own message (which carries the compatibility report and the `plugin enable`
    // hint) is a diagnostic, not a row: the rows are the index a caller scans, and a multi-line
    // report inside one would break that column.
    for done in &run.done {
        if let plugins::Applied::Installed(message) = &done.applied {
            for line in message.lines() {
                streams.err(line);
            }
        } else if let plugins::Applied::Failed(message) = &done.applied {
            streams.err(&format!("takeover: {}: {message}", done.plugin.key));
        }
    }
    // #882: name every skill the payloads carry. Install is inert (§7), so each one stays invisible
    // until `plugin enable` — the case that lost a whole plugin's skills is exactly this silence.
    for done in &run.done {
        let skills = plugins::payload_skills(&done.plugin.install_path);
        if skills.is_empty() {
            continue;
        }
        streams.err(&format!(
            "takeover: {} carries {} skill(s) that stay invisible until `jack plugin enable {}`: {}",
            done.plugin.key,
            skills.len(),
            done.plugin.name,
            skills.join(", ")
        ));
    }
    if !run.wrote {
        streams.err("takeover: nothing to install");
    } else if args.dry_run {
        streams.err("takeover: dry run — nothing was written");
    } else {
        // Install is inert (§7), so the one thing the operator must know is what to do next.
        streams.err(
            "takeover: installed but NOT enabled — run `jack plugin enable <name>` to load a \
plugin in a session",
        );
    }
    if run.failed {
        Outcome::Failed
    } else {
        Outcome::Ok
    }
}

/// Print a config report and choose the exit code (§3.3, §3.5, #743).
///
/// The rows come from [`Report::lines`], the same renderer the in-session surface uses, so the CLI
/// and `/takeover config` cannot drift apart.
///
/// A refusal does NOT abort the report (#743). The walked items were already imported or kept; the
/// defect was that the first differing file returned before a single row was printed and left a
/// wall of `refusing to overwrite …` lines joined onto one line, so the operator could not tell what
/// had landed. Now every row prints (`exists, kept` for a kept one), the run still exits `1` —
/// §3.5's contract — and ONE summary line says how many were kept and that `--force` replaces them.
fn emit(report: &Report, dry_run: bool, streams: &mut Streams) -> Outcome {
    for line in report.lines(dry_run) {
        streams.out(&line);
    }
    let refused = report.refused_paths();
    if !refused.is_empty() {
        // §3.5 still holds: the kept PATH is named on stderr, one line each, so a script can read
        // it. What changed (#743) is that the refusal no longer ABORTS — every row above is a real
        // outcome, and the summary says so instead of leaving the operator unsure whether the run
        // stopped at the first conflict.
        for path in &refused {
            streams.err(&format!(
                "takeover: kept {} (pass --force to replace it)",
                path.display()
            ));
        }
        streams.err(&format!(
            "takeover: {} existing file(s) kept unchanged; everything else above was written",
            refused.len()
        ));
        // A kept file is still exit 1 — the caller asked for an import and did not fully get one.
        return Outcome::Failed;
    }
    if !report.any_write() {
        // "There was nothing to import" is a finding, not a failure (§3.3).
        streams.err("takeover: nothing to import");
    } else if dry_run {
        streams.err("takeover: dry run — nothing was written");
    }
    Outcome::Ok
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use super::*;
    use crate::plugin_install::tests::Scratch;

    /// A SYNTHETIC `$HOME` holding one config layout, so nothing here reads a live tree.
    struct Home {
        dir: PathBuf,
    }

    impl Home {
        fn new() -> Self {
            // The thread id keeps concurrently-running tests off each other's directory.
            let dir = std::env::temp_dir().join(format!(
                "jack-takeover-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join(ident::SOURCE_CONFIG_DIR_NAMES[0]))
                .expect("create the synthetic source layout");
            Self { dir }
        }

        fn source_root(&self) -> PathBuf {
            self.dir.join(ident::SOURCE_CONFIG_DIR_NAMES[0])
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn detect(root: PathBuf) -> TakeoverArgs {
        TakeoverArgs {
            command: TakeoverCommand::Detect(DetectArgs {
                root: Some(root),
                limit: None,
                all_projects: false,
            }),
        }
    }

    /// #329 requirement (a): takeover installs into the PROJECT's `.jack/`, not the user scope.
    ///
    /// This is the reported bug. The assertion is on WHERE the pin landed, checked in the project
    /// store and NEGATIVELY in the user store: a scope that silently defaulted to user would still
    /// satisfy a bare "something was installed".
    ///
    /// `--user` is asserted in the same test, because the pair is the contract: the default moved,
    /// and the old behaviour must still be reachable on purpose.
    #[test]
    fn plugins_go_into_the_project_scope_unless_user_is_asked_for() {
        let _cwd = crate::plugin_cmd::tests::cwd_lock();
        let work = Scratch::new("pl-scope");
        let config_home = work.path().join("home");
        let project = work.path().join("project");
        let payload = work.path().join("payload");
        let source = work.path().join("source");

        // A plugin root and a source record pointing at it.
        std::fs::create_dir_all(payload.join(crate::plugin_ident::MANIFEST_DIR)).expect("manifest");
        std::fs::write(
            payload
                .join(crate::plugin_ident::MANIFEST_DIR)
                .join(crate::plugin_ident::PLUGIN_FILE),
            r#"{"name":"widget","version":"1.0.0"}"#,
        )
        .expect("manifest");
        std::fs::create_dir_all(source.join("plugins")).expect("source plugins");
        std::fs::write(
            source.join("plugins").join(plugins::RECORD_FILE),
            format!(
                r#"{{"plugins":{{"widget@src":[{{"installPath":"{}","version":"1.0.0"}}]}}}}"#,
                payload.display()
            ),
        )
        .expect("record");
        std::fs::create_dir_all(&project).expect("project dir");

        let was = std::env::current_dir().expect("cwd");
        let had_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &config_home);
        std::env::set_var("JACK_CONFIG_DIR", config_home.join("cfg"));
        std::env::set_current_dir(&project).expect("enter project");

        let default_run = capture(&TakeoverArgs {
            command: TakeoverCommand::Plugins(PluginsArgs {
                only: Vec::new(),
                dry_run: false,
                force: false,
                root: Some(source.clone()),
                user: false,
            }),
        });

        let project_store = crate::plugin_install::Store::at(&project.join(".jack"));
        let user_store = crate::plugin_install::Store::at(&config_home);

        // The adopted plugin must be ENABLED as well: an inert install is what made a takeover's
        // plugins land and load nothing, so a disabled pin would be the same bug by another route.
        let in_project = project_store.installed().expect("project lockfile");
        let entry = in_project
            .get("widget@local")
            .expect("the pin must be PROJECT-scoped");
        assert!(entry.enabled, "takeover must enable what it adopts");
        assert!(
            !user_store
                .installed()
                .expect("user lockfile")
                .contains_key("widget@local"),
            "a default takeover must not pin the user store"
        );

        std::env::set_current_dir(&was).expect("restore cwd");
        match had_home {
            Some(home) => std::env::set_var("HOME", home),
            None => std::env::remove_var("HOME"),
        }
        std::env::remove_var("JACK_CONFIG_DIR");

        assert!(!default_run.failed, "the default takeover run succeeded");
        assert!(
            default_run.stderr.contains("project scope"),
            "the run names the scope it chose: {:?}",
            default_run.stderr
        );
        assert!(
            project.join(".jack").is_dir(),
            "the project store is `<cwd>/.jack` — the same place the load path reads"
        );
    }

    /// What the in-session surface gets is exactly what the CLI would put on each stream (#587).
    ///
    /// This asserts the two properties that make the parity claim MEANINGFUL and checkable
    /// without a compiler on this host:
    ///
    /// 1. **Both lines land on the right stream.** `detect` writes its report to stdout and its
    ///    closing diagnostic to stderr (§3.3); if the seam ever crossed them, this fails.
    /// 2. **`stdout` is non-empty.** That is what rules out the vacuous reading — a sink that
    ///    captured nothing at all would satisfy an equality against an empty string, so the test
    ///    refuses to pass unless the rendering really produced rows.
    ///
    /// The source root is the synthetic one, so this never reads or writes the operator's install.
    /// `destination_home` still resolves the REAL `$HOME` (it is a read of the destination, not of
    /// the source), which is why the assertion is on the report's own line and not on the whole
    /// transcript: the destination path is whatever this host has.
    ///
    /// What it does NOT prove, stated rather than implied: that the bytes equal a `println!` run
    /// of the same verb. Both sinks here go through [`Streams`], so that comparison would be the
    /// buffered arm against itself. The CLI arm is `Streams::Stdio`'s `println!`/`eprintln!`, one
    /// arm of one `match` on the same `&str`, which is why the seam is the whole mechanism; the
    /// end-to-end byte comparison needs the CI-built binary and is named as non-coverage in the MR.
    #[test]
    fn capture_puts_each_stream_where_the_cli_puts_it() {
        let home = Home::new();
        let captured = capture(&detect(home.source_root()));

        assert!(
            !captured.failed,
            "detect on a readable layout succeeds: {captured:?}"
        );
        assert!(
            !captured.stdout.is_empty(),
            "the rows are the point — an empty capture would make this test vacuous: {captured:?}"
        );
        assert!(
            captured.stdout.contains("source root:"),
            "the report's rows belong on stdout (§3.3): {captured:?}"
        );
        assert!(
            !captured.stderr.contains("source root:"),
            "the rows must not cross onto the diagnostics stream: {captured:?}"
        );
        assert!(
            captured
                .stdout
                .contains(&home.source_root().display().to_string()),
            "the report must name the root it was given, not one it resolved itself: {captured:?}"
        );

        let transcript = captured.transcript();
        assert!(
            transcript.starts_with(&captured.stdout),
            "the transcript is the rows first, then the diagnostics"
        );
    }

    /// A verb that only reports a problem writes NOTHING to stdout (§3.3) — the reading a caller
    /// relies on to tell "no values" from "no answer".
    #[test]
    fn a_failure_writes_nothing_to_stdout() {
        let home = Home::new();
        let missing = home.dir.join("does-not-exist");
        let captured = capture(&detect(missing));

        assert!(
            captured.failed,
            "an unreadable root is a failure: {captured:?}"
        );
        assert!(
            captured.stdout.is_empty(),
            "a failure leaves stdout empty (§3.3): {captured:?}"
        );
        assert!(
            !captured.stderr.is_empty(),
            "and says why on the diagnostics stream: {captured:?}"
        );
    }

    /// The two `Streams` arms put the same text on the same stream, adding only the newline the
    /// CLI's `println!` adds.
    ///
    /// This is the property the whole seam rests on: `capture` differs from `run` by which arm is
    /// installed, so the arms must agree on everything except where the bytes go. It checks the
    /// buffered arm's output only — the stdio arm's own text goes to the process's stdout, which a
    /// unit test cannot read, and asserting nothing about it here is the honest limit.
    #[test]
    fn the_buffered_arm_adds_only_the_newline() {
        let mut buffered = Streams::Buffered {
            stdout: String::new(),
            stderr: String::new(),
            in_session: false,
        };
        buffered.out("a value");
        buffered.err("a diagnostic");
        let Streams::Buffered { stdout, stderr, .. } = buffered else {
            unreachable!("this test installs the buffered arm")
        };
        // `out`/`err` take the line WITHOUT its newline and supply it, matching `println!`.
        assert_eq!(stdout, "a value\n");
        assert_eq!(stderr, "a diagnostic\n");
    }

    /// #589 guard: a listing with no `--limit` prints EVERY session and never the truncation line.
    ///
    /// This is the property the issue asks for by name — `… 119 more` must not be the only answer.
    /// It drives [`session_list`] rather than [`session_pick`]: the picker is a TTY decision, and a
    /// test that read one would take the terminal out from under the suite.
    #[test]
    fn every_session_is_listed_without_a_limit() {
        let home = Home::new();
        let root = home.source_root();
        let slug = root.join("projects").join("-home-x-proj");
        std::fs::create_dir_all(&slug).expect("create the slug directory");
        // More rows than any plausible built-in cap, so a hidden cap would show up as missing ids.
        let ids: Vec<String> = (0..30).map(|n| format!("session-{n:02}")).collect();
        for id in &ids {
            std::fs::write(
                slug.join(format!("{id}.jsonl")),
                "{\"type\":\"user\",\"cwd\":\"/home/u/proj\",\"message\":{}}",
            )
            .expect("write a transcript");
        }

        // The CLI view explicitly: this test holds the BINARY's rule (every row), and the pane's
        // page-of-20 is a different contract (#736 d).
        let capture = capture_with(
            &TakeoverArgs {
                command: TakeoverCommand::Session(SessionArgs {
                    verb: Some("list".to_string()),
                    uuid: None,
                    dry_run: false,
                    force: false,
                    limit: None,
                    all_projects: false,
                    root: Some(root),
                }),
            },
            false,
        );

        assert!(!capture.failed, "a listing succeeds: {capture:?}");
        for id in &ids {
            assert!(
                capture.stdout.contains(id.as_str()),
                "row {id} must be listed — a cap here is the dead end #589 forbids: {}",
                capture.stdout.len()
            );
        }
        assert!(
            !capture.stdout.contains("more (omit --limit"),
            "with no --limit there is nothing to hold back: {}",
            capture.stdout.len()
        );
    }

    /// #736 (d): the in-session pane narrows to the CURRENT project, holds one page, and says how
    /// to widen — while the CLI view of the same tree still lists everything.
    ///
    /// Driven through [`emit_session_rows`] with the cwd passed IN, because [`session_list`] reads
    /// the PROCESS's current directory and a test cannot set that for itself (the suite runs in
    /// parallel, and `set_current_dir` is process-wide). The renderer is the whole of the behaviour
    /// under test anyway: the two surfaces differ only by the `in_session` flag.
    #[test]
    fn the_in_session_pane_narrows_to_the_current_project_and_one_page() {
        let home = Home::new();
        let root = home.source_root();
        // Rows are written with an EXPLICIT age rather than relying on the wall clock. These 66
        // writes all land inside one filesystem timestamp tick, so every row tied on `modified` and
        // the order fell through to the id tie-break — which sorts `other-1` AFTER all 25 `mine-*`
        // rows, so on a full page it never appeared: `--all-projects must reach another project`
        // failed on a tree it had itself just created (#709). The ages below make the intended
        // newest-first order a property of the fixture instead of the host's clock.
        let now = SystemTime::now();
        let write = |slug: &str, cwd: &str, id: &str, age_secs: u64| {
            let dir = root.join("projects").join(slug);
            std::fs::create_dir_all(&dir).expect("create the slug directory");
            let path = dir.join(format!("{id}.jsonl"));
            std::fs::write(
                &path,
                format!("{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{}}}}"),
            )
            .expect("write a transcript");
            std::fs::File::options()
                .write(true)
                .open(&path)
                .expect("open the transcript to stamp its mtime")
                .set_times(
                    std::fs::FileTimes::new().set_modified(now - Duration::from_secs(age_secs)),
                )
                .expect("stamp the transcript mtime");
        };
        // The operator's own project, with more rows than one page (oldest: mine-24 … mine-00).
        for n in 0..25 {
            write("-work-mine", "/work/mine", &format!("mine-{n:02}"), 100 + n);
        }
        // A different operator project — NEWER than every row above, so it leads the widened page
        // instead of sorting behind a full one — and an automated project under a hidden component.
        write("-work-other", "/work/other", "other-1", 50);
        for n in 0..40 {
            write(
                "-home-u--observer-sessions",
                "/home/u/.observer/observer-sessions",
                &format!("obs-{n:02}"),
                1000 + n,
            );
        }

        let entries = session::scan(&root);
        let dest = home.dir.join("dest");
        let current = std::path::Path::new("/work/mine");
        let render = |in_session: bool, all_projects: bool, limit: Option<usize>| {
            let mut streams = Streams::Buffered {
                stdout: String::new(),
                stderr: String::new(),
                in_session: false,
            };
            emit_session_rows(
                &entries,
                &dest,
                limit,
                "",
                Some(current),
                in_session,
                all_projects,
                &mut streams,
            );
            let Streams::Buffered { stdout, .. } = streams else {
                unreachable!("this test installs the buffered arm")
            };
            stdout
        };

        // Narrowed: this project's rows, one page, nothing from the other project or the
        // automated one — but the collapsed count still accounts for what was held back.
        let mine = render(true, false, None);
        let row_count = mine.lines().filter(|l| l.contains("mine-")).count();
        assert!(
            row_count > 0,
            "the current project's rows must be listed: {mine}"
        );
        assert!(
            row_count <= IN_SESSION_PAGE,
            "the pane holds one page ({IN_SESSION_PAGE}), got {row_count}: {mine}"
        );
        assert!(
            mine.contains("more (pass --limit N"),
            "a page must say how to see the rest: {mine}"
        );
        assert!(
            !mine.contains("other-1"),
            "another project's row must not appear while narrowed: {mine}"
        );
        assert!(
            !mine.contains("obs-00"),
            "an automated project's session must not appear while narrowed: {mine}"
        );
        assert!(
            mine.contains("automated sessions"),
            "the collapsed automated projects must still be accounted for: {mine}"
        );

        // --all-projects widens it: the other project appears, the automated one stays collapsed.
        let wide = render(true, true, None);
        assert!(
            wide.contains("other-1"),
            "--all-projects must reach another project: {wide}"
        );
        assert!(
            !wide.contains("obs-00"),
            "automated projects stay collapsed even widened: {wide}"
        );

        // The CLI view of the SAME tree is unchanged: every project, every row, no page.
        let cli = render(false, false, None);
        for id in ["other-1", "obs-00"] {
            assert!(
                cli.contains(id),
                "the CLI lists {id}; narrowing is the pane's default, not the binary's: {cli}"
            );
        }
        assert!(
            !cli.contains("more (pass --limit N"),
            "the CLI view never pages: {cli}"
        );
    }

    /// #736 (d): the pane falls back to every operator project (and says so) when nothing is filed
    /// under the current cwd, rather than showing an empty pane.
    #[test]
    fn the_in_session_pane_with_no_sessions_for_this_project_still_shows_something() {
        let home = Home::new();
        let root = home.source_root();
        let dir = root.join("projects").join("-work-other");
        std::fs::create_dir_all(&dir).expect("create the slug directory");
        std::fs::write(
            dir.join("other-1.jsonl"),
            "{\"type\":\"user\",\"cwd\":\"/work/other\",\"message\":{}}",
        )
        .expect("write a transcript");

        let entries = session::scan(&root);
        let mut streams = Streams::Buffered {
            stdout: String::new(),
            stderr: String::new(),
            in_session: false,
        };
        emit_session_rows(
            &entries,
            &home.dir.join("dest"),
            None,
            "",
            Some(std::path::Path::new("/work/nothing-here")),
            true,
            false,
            &mut streams,
        );
        let Streams::Buffered { stdout, .. } = streams else {
            unreachable!("this test installs the buffered arm")
        };
        assert!(
            stdout.contains("no sessions for this project"),
            "an unmatched cwd must say so: {stdout}"
        );
        assert!(
            stdout.contains("other-1"),
            "and still show a reachable project rather than a dead end: {stdout}"
        );
    }

    /// #736 (d): `--limit` is honoured across the whole listing, not per section.
    ///
    /// The operator saw `--limit 10` print ~20 rows because the cap was applied inside each
    /// rendering section. Here one limit applies to the rows the caller asked for.
    #[test]
    fn a_limit_caps_the_rows_a_caller_asked_for() {
        let home = Home::new();
        let root = home.source_root();
        let dir = root.join("projects").join("-work-mine");
        std::fs::create_dir_all(&dir).expect("create the slug directory");
        for n in 0..30 {
            std::fs::write(
                dir.join(format!("mine-{n:02}.jsonl")),
                "{\"type\":\"user\",\"cwd\":\"/work/mine\",\"message\":{}}",
            )
            .expect("write a transcript");
        }
        let capped = capture_with(
            &TakeoverArgs {
                command: TakeoverCommand::Session(SessionArgs {
                    verb: Some("list".to_string()),
                    uuid: None,
                    dry_run: false,
                    force: false,
                    limit: Some(5),
                    all_projects: true,
                    root: Some(root),
                }),
            },
            true,
        );
        assert!(!capped.failed, "the listing succeeds: {capped:?}");
        let rows = capped
            .stdout
            .lines()
            .filter(|l| l.contains("mine-"))
            .count();
        assert!(
            rows <= 5,
            "--limit 5 must hold the listing to 5 rows, got {rows}: {}",
            capped.stdout
        );
    }

    /// A synthetic root pair and one transcript under `home`, for the cross-root search tests.
    ///
    /// The transcripts live under a scratch home, never the operator's install: `find_session` is
    /// handed these roots explicitly (see its `others` parameter), so no test walks a real tree.
    ///
    /// There is only ONE default layout name now, so index 0 is that name and any other index gets
    /// a suffixed directory: the cross-root tests need two DISTINCT roots, not two layouts.
    fn root_with_session(home: &Home, layout: usize, id: &str) -> source::SourceRoot {
        let name = match layout {
            0 => ident::SOURCE_CONFIG_DIR_NAMES[0].to_owned(),
            n => format!("{}-{n}", ident::SOURCE_CONFIG_DIR_NAMES[0]),
        };
        let path = home.dir.join(name);
        let slug = path.join("projects").join("-home-u-proj");
        std::fs::create_dir_all(&slug).expect("create the slug directory");
        std::fs::write(
            slug.join(format!("{id}.jsonl")),
            "{\"type\":\"user\",\"cwd\":\"/home/u/proj\",\"message\":{}}",
        )
        .expect("write a transcript");
        source::SourceRoot {
            path,
            origin: source::RootOrigin::Default(source::DefaultLayout::Official),
        }
    }

    /// #736 (g): an id that is not under the resolved root IS found under the other default
    /// layout, and the result names which root held it — so the caller can say where it came from.
    #[test]
    fn an_id_missing_from_the_resolved_root_is_found_in_the_other() {
        let home = Home::new();
        let resolved = root_with_session(&home, 0, "in-the-first");
        let other = root_with_session(&home, 1, "only-in-the-second");

        let (found, found_under) = find_session(
            &resolved,
            session::scan(&resolved.path),
            "only-in-the-second",
            std::slice::from_ref(&other),
        )
        .expect("the second root holds the id");

        assert_eq!(found.id, "only-in-the-second");
        assert_eq!(
            found_under.path, other.path,
            "the result must name the root that actually held the transcript, not the one searched first"
        );
    }

    /// The primary root wins when both hold the id: the search short-circuits, so an operator who
    /// got the id from THIS install is never silently switched to the other layout's copy.
    #[test]
    fn the_resolved_root_wins_when_both_hold_the_id() {
        let home = Home::new();
        let resolved = root_with_session(&home, 0, "shared-id");
        let other = root_with_session(&home, 1, "shared-id");

        let (found, found_under) = find_session(
            &resolved,
            session::scan(&resolved.path),
            "shared-id",
            std::slice::from_ref(&other),
        )
        .expect("the first root holds the id");

        assert_eq!(found.id, "shared-id");
        assert_eq!(found_under.path, resolved.path);
    }

    /// Not found anywhere: the error names EVERY root that was searched and points at `--root`.
    ///
    /// This is the load-bearing half of (g). The old message said "in the source install" without
    /// saying which install, which is what left the operator unable to act on it.
    #[test]
    fn a_missing_id_names_every_root_it_searched() {
        let home = Home::new();
        let resolved = root_with_session(&home, 0, "present");
        let other = root_with_session(&home, 1, "also-present");

        let err = find_session(
            &resolved,
            session::scan(&resolved.path),
            "absent",
            std::slice::from_ref(&other),
        )
        .expect_err("neither root holds this id");

        assert!(
            err.contains(&resolved.path.display().to_string()),
            "the error must name the resolved root: {err}"
        );
        assert!(
            err.contains(&other.path.display().to_string()),
            "the error must name the second root it searched: {err}"
        );
        assert!(
            err.contains("--root"),
            "the error must tell the operator how to search elsewhere: {err}"
        );
    }

    /// #736 (h): an unreadable root fails with the path that was RESOLVED and the rule that chose
    /// it — not with the caller's unexpanded shorthand echoed back.
    #[test]
    fn an_unreadable_root_error_names_the_resolved_path_and_its_origin() {
        let home = Home::new();
        let missing = home.dir.join("does-not-exist");

        let err = resolved_root(Some(&missing)).expect_err("this directory does not exist");

        assert!(
            err.contains(&missing.display().to_string()),
            "the error names the resolved path: {err}"
        );
        assert!(
            err.contains("--root"),
            "and the rule that produced it, so the operator knows the flag took effect: {err}"
        );
    }

    /// Wait (bounded) for a released session to read as FREE (#857).
    ///
    /// Dropping the handle is atomic against this process but **not** against its process tree.
    /// `Session::open` takes the lock and then spawns `git rev-parse` for `detect_git_branch`, and a
    /// child forked between `fork` and `exec` inherits a duplicate of the lock descriptor — `flock`
    /// lives on the shared open file description, so the lock outlives `drop` until that child
    /// execs. Asserting free synchronously therefore races the suite's own forks, which is the same
    /// shape #784 fixed in `jack-core` (the panic names OUR pid, so it is ours, not another test).
    ///
    /// 5 s is far beyond the couple of milliseconds an exec takes; the wait only ever costs that if
    /// the release really is broken, which is what the bound is there to catch.
    // `tui`-gated like its only caller, so a non-`tui` test build does not see it as dead code.
    #[cfg(feature = "tui")]
    fn wait_free(store: &jack_core::session::SessionStore, id: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while store.holder_of(id).is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "{id} still reads in use long after its handle was dropped"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// #753 items 1 and 4: a picker row shows the session's RECORDED title (what `/rename`
    /// persists) and marks it in use while another holder has it open.
    ///
    /// Both halves are the operator-facing contract, and both are easy to lose silently: the name
    /// falls back through five sources, so a regression that dropped `custom-title` precedence
    /// would still render a plausible first-message summary, and `in_use` would still render as
    /// empty rather than wrong. Pinning both here keeps the row honest.
    // `resume_rows` is itself `#[cfg(feature = "tui")]`: the picker only exists in a build that
    // can draw it, so this test is gated with the function it exercises.
    #[cfg(feature = "tui")]
    #[test]
    fn a_picker_row_carries_the_recorded_title_and_marks_a_held_session() {
        let home = std::env::temp_dir().join(format!(
            "jack-753-rows-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let work = home.join("work");
        std::fs::create_dir_all(&work).expect("scratch workspace");

        let store = jack_core::session::SessionStore::new(home.clone(), work.clone());
        const ID: &str = "75375378-3753-4753-8753-753753753756";
        let held = store.create(ID).expect("create the session");
        let mut held = held;
        held.record_custom_title("pptp-fix").expect("record title");
        // A turn's worth of records, so the row is not the "(empty session)" case: the title is
        // what must win, and a summary is available for it to wrongly win over.
        // #962 v3/fs37: the row is written by the PRODUCT's own writer, `Session::record_prompt`
        // — what `begin_turn` (turn.rs:590) calls to open a turn — so the class of the row here is
        // the class the product really writes, not one invented for the test. `Task` was wrong: a
        // takeover copies the source transcript and then tells the operator to `--resume` it, and
        // every prompt that opens a turn is recorded as `Operator`. It is also written NOT meta,
        // which `Task` was being paired with, against the classing (`Origin::Task` is non-meta).
        held.record_prompt("carry on with the queue")
            .expect("user turn");

        let rows = resume_rows(&store, None).expect("rows");
        let row = rows
            .iter()
            .find(|r| r.id == ID)
            .expect("the session is offered");
        assert_eq!(
            row.name, "pptp-fix",
            "the row shows the recorded title, not a first-message summary"
        );
        let in_use = row
            .in_use
            .as_deref()
            .expect("a held session is marked in use, not hidden and not blank");
        assert!(
            in_use.contains(&std::process::id().to_string()),
            "the mark names the holding pid: {in_use}"
        );

        drop(held);
        // Not `row.in_use.is_none()` on the first read: a fork child mid-exec still holds the
        // descriptor, so the release is not yet observable here — see `wait_free`.
        wait_free(&store, ID);
        let rows = resume_rows(&store, None).expect("rows");
        let row = rows.iter().find(|r| r.id == ID).expect("still offered");
        assert!(
            row.in_use.is_none(),
            "a released session is no longer marked in use: {:?}",
            row.in_use
        );
        assert_eq!(row.name, "pptp-fix", "the title survives the release");

        let _ = std::fs::remove_dir_all(&home);
    }
}
