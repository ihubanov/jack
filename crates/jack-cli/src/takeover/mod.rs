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
}

/// `takeover detect` — recon; always the first command (spec §3.2).
#[derive(Debug, Args)]
pub struct DetectArgs {
    /// The source install's config root.
    #[arg(long, value_name = "DIR")]
    pub root: Option<PathBuf>,
    /// Show at most N sessions (default: every session — a list never hides rows behind a cap).
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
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
    /// Show at most N sessions (default: every session — a list never hides rows behind a cap).
    #[arg(long, value_name = "N")]
    pub limit: Option<usize>,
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
    Buffered { stdout: String, stderr: String },
}

impl Streams {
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
    let mut streams = Streams::Buffered {
        stdout: String::new(),
        stderr: String::new(),
    };
    let outcome = dispatch(args, &mut streams);
    let Streams::Buffered { stdout, stderr } = streams else {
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
    emit_session_rows(&entries, &home, args.limit, "  ", streams);
    Outcome::Ok
}

/// The session rows both `detect` and `session list` show (§589).
///
/// One function, not two. The two verbs used to render different tables from the same data — `detect`
/// printed `id size new|held cwd` and capped at 20 behind `… N more`, `list` printed
/// `id started bytes cwd` — so an operator comparing them had to work out which column meant what,
/// and the cap made the 21st session unreachable from the only command that lists it.
///
/// Every row carries the session's human name, the last-modified time and a human size. Rows are
/// newest-first, and `limit` truncates ONLY when the caller asked for it: with no `--limit` every
/// session is printed, because a list that silently hides rows is the bug this fixes.
fn emit_session_rows(
    entries: &[session::SessionEntry],
    home: &Path,
    limit: Option<usize>,
    indent: &str,
    streams: &mut Streams,
) {
    let mut sorted = entries.to_vec();
    session::sort_newest_first(&mut sorted);
    streams.out(&format!(
        "{indent}{:<38} {:<30} {:<16} {:>9}  cwd",
        "id", "name", "modified", "size"
    ));
    let shown = limit.map_or(sorted.len(), |n| n.min(sorted.len()));
    for entry in sorted.iter().take(shown) {
        let mut probe = entry.clone();
        // A summary read, not a full scan: a real tree holds thousands of transcripts (§3.2).
        let _ = session::inspect_bounded(&mut probe, Some(session::SUMMARY_RECORDS));
        let name = probe
            .name
            .as_deref()
            .map_or_else(|| "-".to_string(), |n| session::elide(n, 30));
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
    if shown < sorted.len() {
        // Reachable, not a dead end: the default is every row, so this only appears when the caller
        // asked for a limit and says how to lift it.
        streams.out(&format!(
            "{indent}… {} more (omit --limit to list every session)",
            sorted.len() - shown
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
    let report = match config_import::run(&root.path, &home, &cwd, scope, args.dry_run, args.force)
    {
        Ok(report) => report,
        Err(e) => return fail(&e, streams),
    };
    emit(&report, args.dry_run, streams)
}

/// `session <uuid|latest|list|info>` (§5.2, §5.3).
fn run_session(args: &SessionArgs, streams: &mut Streams) -> Outcome {
    // `--limit` truncates a LISTING. Accepting it on `info` or an import would silently do nothing,
    // which reads as "the flag worked and there was one row" — so it is refused instead (§589).
    if args.limit.is_some() && args.verb.as_deref() != Some("list") {
        return fail("--limit applies to `session list` only", streams);
    }
    match (args.verb.as_deref(), args.uuid.as_deref()) {
        (Some("list"), None) => session_list(args.root.as_deref(), args.limit, streams),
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
            let rows = match picker_rows(root_arg) {
                Ok(rows) => rows,
                Err(e) => return fail(&e, streams),
            };
            if rows.is_empty() {
                // An empty source is a finding, not a failure (§3.3).
                streams.out("no sessions found in the source install");
                return Outcome::Ok;
            }
            return match jack_tui::session_picker::run(rows) {
                jack_tui::SessionChoice::Import { id } => {
                    session_import(root_arg, &id, false, false, streams)
                }
                jack_tui::SessionChoice::Cancel => Outcome::Ok,
                // Unreachable here: this picker is built in Import mode, which never resolves to
                // `Resume`. The arm exists because the enum is shared with `/resume` (#693), and a
                // wildcard would silently swallow a future variant instead of failing to compile.
                jack_tui::SessionChoice::Resume { .. } => Outcome::Ok,
            };
        }
    }
    // Not a TTY, or a build without the terminal stack: the plain list, every row, no cap.
    session_list(root_arg, None, streams)
}

/// Build the interactive picker's rows (#589), newest first, from the same bounded summary read
/// the listing does — so a row in the picker and the same row in `session list` carry identical
/// name, size, time and `[held]` state.
///
/// Gated on `tui`: the rows are a `jack_tui` type and the only caller is the picker path, so a
/// default build would otherwise carry a dead public function (`-D warnings` refuses it).
#[cfg(feature = "tui")]
pub fn picker_rows(root_arg: Option<&Path>) -> Result<Vec<jack_tui::SessionRow>, String> {
    let root = resolved_root(root_arg)?;
    let home = source::destination_home()?;
    let mut entries = session::scan(&root.path);
    session::sort_newest_first(&mut entries);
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
        });
    }
    Ok(rows)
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
        rows.push(jack_tui::SessionRow {
            id: probe.id.clone(),
            // Whole, as in `picker_rows`: the render elides to the column, and the detail view
            // prints and the filter matches on this same field.
            name: probe
                .name
                .as_deref()
                .map_or_else(|| "-".to_string(), str::to_string),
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
    if store.exists(word) {
        return Some(word.to_string());
    }
    let slug = jack_core::session::project_slug(store.cwd());
    let mut entries = session::scan_slug(&store.project_dir(), &slug);
    session::sort_newest_first(&mut entries);
    for entry in &mut entries {
        // A summary read, exactly as the picker's rows do, so the name resolved here is the name
        // that row showed.
        let _ = session::inspect_bounded(entry, Some(session::SUMMARY_RECORDS));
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

fn session_list(root_arg: Option<&Path>, limit: Option<usize>, streams: &mut Streams) -> Outcome {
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
    emit_session_rows(&entries, &home, limit, "", streams);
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

/// Print a config report and choose the exit code (§3.3, §3.5).
fn emit(report: &Report, dry_run: bool, streams: &mut Streams) -> Outcome {
    if report.any_refused() {
        for path in report.refused_paths() {
            streams.err(&format!(
                "takeover: refusing to overwrite {} (pass --force)",
                path.display()
            ));
        }
        return Outcome::Failed;
    }
    // The banner leads the block (#736), so the mode is read before the columns rather than
    // inferred from them — and every row below it is in the matching tense.
    if let Some(header) = Report::header(dry_run) {
        streams.out(header);
    }
    for item in &report.items {
        streams.out(&item.row(dry_run));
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
    use super::*;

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
            }),
        }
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
        };
        buffered.out("a value");
        buffered.err("a diagnostic");
        let Streams::Buffered { stdout, stderr } = buffered else {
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

        let capture = capture(&TakeoverArgs {
            command: TakeoverCommand::Session(SessionArgs {
                verb: Some("list".to_string()),
                uuid: None,
                dry_run: false,
                force: false,
                limit: None,
                root: Some(root),
            }),
        });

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

    /// A synthetic root pair and one transcript under `home`, for the cross-root search tests.
    ///
    /// The transcripts live under a scratch home, never the operator's install: `find_session` is
    /// handed these roots explicitly (see its `others` parameter), so no test walks a real tree.
    fn root_with_session(home: &Home, layout: usize, id: &str) -> source::SourceRoot {
        let path = home.dir.join(ident::SOURCE_CONFIG_DIR_NAMES[layout]);
        let slug = path.join("projects").join("-home-u-proj");
        std::fs::create_dir_all(&slug).expect("create the slug directory");
        std::fs::write(
            slug.join(format!("{id}.jsonl")),
            "{\"type\":\"user\",\"cwd\":\"/home/u/proj\",\"message\":{}}",
        )
        .expect("write a transcript");
        // The index names the layout the same way `source::default_under` does, so the origin a
        // test reports is the one that layout would really carry.
        let origin = if layout == 0 {
            source::DefaultLayout::Official
        } else {
            source::DefaultLayout::Renamed
        };
        source::SourceRoot {
            path,
            origin: source::RootOrigin::Default(origin),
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
}
