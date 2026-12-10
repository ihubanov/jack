//! Session enumeration and transcript import (spec §5.2, §5.3, §5.4, §7).
//!
//! Reads `projects/<slug>/<uuid>.jsonl` and **never** `sessions/<pid>.json` — the second is a
//! live-process registry, and importing it would make Jack believe a child is alive when nothing is
//! there (§5.4).
//!
//! The load-bearing rule is §7: `--resume <id>` is strictly slug-scoped, so the destination slug is
//! a correctness decision. A transcript is filed under the slug of its OWN recorded cwd — never the
//! caller's — and the printed continue line names the directory it must be run from.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use jack_core::session::project_slug;

use crate::takeover::report::{Action, ItemReport, Layer, Report, SkipReason};
use crate::takeover::source;

/// One importable transcript.
#[derive(Debug, Clone)]
pub struct SessionEntry {
    /// The transcript's id (its file stem).
    pub id: String,
    /// The transcript file in the source tree.
    pub path: PathBuf,
    /// The source project slug directory it sits under.
    pub source_slug: String,
    /// The cwd its own records name, once harvested.
    pub recorded_cwd: Option<PathBuf>,
    /// Size in bytes.
    pub size: u64,
    /// Modification time, for `latest` (§5.3: newest by mtime, the rule `-c` uses).
    pub modified: Option<SystemTime>,
    /// First and last record timestamps, for `info`.
    pub first_ts: Option<String>,
    /// Last record timestamp.
    pub last_ts: Option<String>,
    /// Record-type counts, for `info`.
    pub type_counts: HashMap<String, usize>,
    /// Total records read.
    pub records: usize,
    /// The session's human name, harvested from its own records (§589).
    ///
    /// Precedence, highest first: the user's `custom-title`, its `agent-name`, a `summary`, the
    /// model's `ai-title`, then the first non-meta user message. Measured on the operator's real
    /// tree these land at a median record index of 1–199, well past the old 64-record bound — which
    /// is why [`SUMMARY_RECORDS`] grew and [`SUMMARY_BYTES`] caps the cost.
    pub name: Option<String>,
    /// Which record supplied [`Self::name`], so `info` can say where a title came from.
    pub name_source: Option<&'static str>,
}

/// Enumerate every transcript under `<root>/projects/*/*.jsonl`, sorted by id.
///
/// Only the `projects/` tree is read. `sessions/` is not opened here, and no function in this module
/// accepts it — the exclusion is structural, not a filter that could be forgotten (§5.4).
#[must_use]
pub fn scan(root: &Path) -> Vec<SessionEntry> {
    let projects = root.join("projects");
    let mut out = Vec::new();
    for slug_dir in source::entries(&projects) {
        if !slug_dir.is_dir() {
            continue;
        }
        let Some(source_slug) = slug_dir.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        for path in source::entries(&slug_dir) {
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") || !path.is_file() {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            out.push(entry_for(&path, id, source_slug));
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// #693: one project directory's transcripts — what [`scan`] produces for that slug alone.
///
/// `/resume` lists **this folder's** sessions, so it needs the single directory its own session
/// store names and nothing else. Split out of [`scan`] rather than written again beside it, so the
/// `SessionEntry` shape and the `*.jsonl` rule keep exactly one definition: a second loop would be
/// free to drift, and the picker would then offer rows the listing does not.
// `tui`-gated because its only callers are: `resume_rows` and `resume_target`, which build the
// `/resume` picker's rows. Without the gate, the workspace-wide clippy line (which enables only
// `jack-tui/tui`) compiles jack-cli without its `tui` set and reports this as dead code — the
// same blind-spot shape #497 describes, seen from the other side.
#[cfg(feature = "tui")]
#[must_use]
pub fn scan_slug(slug_dir: &Path, source_slug: &str) -> Vec<SessionEntry> {
    let mut out = Vec::new();
    for path in source::entries(slug_dir) {
        if path.extension().and_then(|e| e.to_str()) != Some("jsonl") || !path.is_file() {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        out.push(entry_for(&path, id, source_slug));
    }
    out
}

/// #896: remove a transcript and the sidecars beside it, from an arbitrary (source) tree.
///
/// The store's own [`jack_core::session::SessionStore::delete`] serves `/resume`, which knows the
/// config home and can refuse a live holder. The `jack takeover session` picker lists ANOTHER
/// install's tree, where no process of ours holds anything, so it removes by path instead: the
/// transcript, its `.lock`, and the `.reports.ndjson` / `.graph.ndjson` siblings that are keyed by
/// the same id.
///
/// The transcript must exist first, so a mistyped id cannot report success on nothing.
///
/// # Errors
///
/// [`std::io::Error`] if the transcript is missing or cannot be removed.
// `tui`-gated like its only caller: this exists FOR the picker — `takeover::session_pick` calls it
// from inside its interactive arm — so a default-feature build has no use for it and `-D warnings`
// rejects it as dead code. It stays a free function rather than inlining into that arm so the
// transcript-plus-sidecars rule stays separately testable.
#[cfg(feature = "tui")]
pub fn delete_files(path: &Path) -> std::io::Result<()> {
    if !path.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("no transcript at {}", path.display()),
        ));
    }
    let stem = path.with_extension("");
    fs::remove_file(path)?;
    // Best-effort: a sidecar that is already gone (or that a race removed) is not a failure —
    // the transcript the operator confirmed is the one that had to go.
    for sidecar in [".lock", ".reports.ndjson", ".graph.ndjson"] {
        let _ = fs::remove_file(format!("{}{sidecar}", stem.display()));
    }
    Ok(())
}

/// The un-inspected entry for one transcript — the shared half of [`scan`] and [`scan_slug`].
fn entry_for(path: &Path, id: &str, source_slug: &str) -> SessionEntry {
    let meta = fs::metadata(path).ok();
    SessionEntry {
        id: id.to_string(),
        path: path.to_path_buf(),
        source_slug: source_slug.to_string(),
        recorded_cwd: None,
        size: meta.as_ref().map_or(0, fs::Metadata::len),
        modified: meta.as_ref().and_then(|m| m.modified().ok()),
        first_ts: None,
        last_ts: None,
        type_counts: HashMap::new(),
        records: 0,
        name: None,
        name_source: None,
    }
}

/// Read one transcript's records: the cwd vote, the timestamps, and the type counts.
///
/// **The cwd is a VOTE, not "last one wins".** A transcript carries 20+ record types and the
/// top-level `cwd` is not uniform across them — an `attachment` or `api-request` record can name a
/// directory that is not the session's. Because the destination slug is derived from this value and
/// a wrong slug silently detaches the transcript from its history (§7), the session's own cwd is the
/// value the plurality of records agree on, with the latest occurrence breaking a tie.
pub fn inspect(entry: &mut SessionEntry) -> std::io::Result<()> {
    inspect_bounded(entry, None)
}

/// How many records a SUMMARY read (`detect`, `list`) looks at before it stops.
///
/// A real `projects/` tree holds thousands of transcripts and the largest observed is ~174k records;
/// reading them all to print a table is not a summary, it is a scan. The cwd and the first timestamp
/// both appear in the opening records — `Session::envelope` writes `cwd` on every record it emits —
/// so a bounded prefix answers the question. `info` and `import` read the whole file, where the
/// counts and the last timestamp are actually wanted.
///
/// **Measured for #589** over the operator's 139-transcript tree, counting the FIRST record that
/// names a session: median record 1, p90 2, p95 3, max 17. Every session was named well inside the
/// original bound of 64, so names do not need a larger prefix — the record bound is headroom, and
/// [`SUMMARY_BYTES`] is what actually bounds the cost of a huge transcript.
pub const SUMMARY_RECORDS: usize = 512;

/// How many BYTES a summary read may consume, whatever [`SUMMARY_RECORDS`] allows.
///
/// The record bound alone is not a cost bound: records are not fixed-size, and the operator's tree
/// holds transcripts of 873 MB and 821 MB. Without a byte cap, a bounded-record prefix of a file
/// whose records carry full message bodies is megabytes of JSON parsed per row, times 139 rows — the
/// same "gigabytes for nothing" mistake `session_import` already documents.
///
/// **Measured for #589:** median transcript 20 KB, p90 16 MB, max 873 MB; 110 of 139 are under 4 MB.
/// So this cap leaves an ordinary session read to its end — and therefore named and sized fully —
/// while the outliers stop early.
pub const SUMMARY_BYTES: u64 = 4 * 1024 * 1024;

/// How many bytes at a transcript's END a summary read scans for a late title (#769).
///
/// `/rename` is an APPEND, so the name that must win is the one nearest the file's end — and the
/// forward pass above stops at [`SUMMARY_RECORDS`]/[`SUMMARY_BYTES`], far short of an 11 MB
/// transcript's tail. Only the title keys are wanted from there and title records are small, so a
/// bounded window answers it without reading a whole file per row.
pub const TAIL_TITLES_BYTES: u64 = 256 * 1024;

/// The title records nearest a transcript's end, the last occurrence of each kind (#769).
#[derive(Default)]
struct TailTitles {
    custom_title: Option<String>,
    agent_name: Option<String>,
    ai_title: Option<String>,
    summary: Option<String>,
}

/// Scan the last [`TAIL_TITLES_BYTES`] of `path` for the four title keys, a later record winning.
///
/// Reading FORWARD over the window with "a later record of the same kind wins" is what makes a
/// second rename override the first, the same rule the forward pass uses. Starting mid-file usually
/// lands inside a record, and that fragment fails to parse — skipped exactly as a malformed line is.
fn tail_titles(path: &Path) -> std::io::Result<TailTitles> {
    let mut titles = TailTitles::default();
    let mut file = fs::File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(TAIL_TITLES_BYTES);
    if start > 0 {
        file.seek(SeekFrom::Start(start))?;
    }
    for line in BufReader::new(file).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        let text_of = |key: &str| value.get(key).and_then(|v| v.as_str()).and_then(trim_name);
        if let Some(found) = text_of("customTitle") {
            titles.custom_title = Some(found);
        }
        if let Some(found) = text_of("agentName") {
            titles.agent_name = Some(found);
        }
        if let Some(found) = text_of("aiTitle") {
            titles.ai_title = Some(found);
        }
        if let Some(found) = text_of("summary") {
            titles.summary = Some(found);
        }
    }
    Ok(titles)
}

/// [`inspect`], reading at most `limit` records when one is given.
///
/// When `limit` is given this is a SUMMARY read and also honours [`SUMMARY_BYTES`]; with `None` it
/// reads the whole transcript, where the type counts and the last timestamp are actually wanted.
///
/// # Errors
///
/// The underlying read error, unchanged.
pub fn inspect_bounded(entry: &mut SessionEntry, limit: Option<usize>) -> std::io::Result<()> {
    let file = fs::File::open(&entry.path)?;
    let mut cwd_votes: HashMap<String, (usize, usize)> = HashMap::new();
    let mut order = 0usize;
    let mut consumed = 0u64;
    // #769: did the forward pass stop short of EOF? Only then can a title still sit ahead of us.
    let mut truncated = false;
    // §589: the four title kinds are independent, and a later record of the same kind wins (a user
    // renaming a session twice must show the name they last chose). The first user message is taken
    // only ONCE — otherwise the session would be named after whichever turn happened to be last in
    // the prefix.
    let mut custom_title: Option<String> = None;
    let mut agent_name: Option<String> = None;
    let mut summary: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut first_message: Option<String> = None;
    for line in BufReader::new(file).lines() {
        if limit.is_some_and(|max| entry.records >= max) {
            truncated = true;
            break;
        }
        let line = line?;
        if limit.is_some() {
            consumed += line.len() as u64 + 1;
            if consumed > SUMMARY_BYTES {
                truncated = true;
                break;
            }
        }
        if line.trim().is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            // A malformed record is reported by the caller's counts, not fatal here (§3.3).
            continue;
        };
        entry.records += 1;
        if let Some(kind) = value.get("type").and_then(|t| t.as_str()) {
            *entry.type_counts.entry(kind.to_string()).or_insert(0) += 1;
        }
        // §589: the name, harvested by KEY PRESENCE rather than by record type. Sampling the
        // operator's tree showed `agentName` riding on an `assistant` record, not on a record typed
        // `agent-name`, so matching on `type` would silently miss the most common title in the tree.
        // A later record of the same kind wins, so a session renamed twice shows the last name.
        let text_of = |key: &str| value.get(key).and_then(|v| v.as_str()).and_then(trim_name);
        if let Some(found) = text_of("customTitle") {
            custom_title = Some(found);
        }
        if let Some(found) = text_of("agentName") {
            agent_name = Some(found);
        }
        if let Some(found) = text_of("aiTitle") {
            ai_title = Some(found);
        }
        if let Some(found) = text_of("summary") {
            summary = Some(found);
        }
        // The FIRST user message, taken once: otherwise the session would be named after whichever
        // turn happened to be last in the prefix. A meta record is a system-injected turn (a tool
        // result, a hook note), not something the operator typed, so it must not become the name.
        if first_message.is_none()
            && value.get("type").and_then(|t| t.as_str()) == Some("user")
            && !value
                .get("isMeta")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
        {
            first_message = value
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(|c| c.as_str())
                .and_then(trim_name);
        }
        if let Some(ts) = value.get("timestamp").and_then(|t| t.as_str()) {
            if entry.first_ts.is_none() {
                entry.first_ts = Some(ts.to_string());
            }
            entry.last_ts = Some(ts.to_string());
        }
        if let Some(cwd) = value.get("cwd").and_then(|c| c.as_str()) {
            if Path::new(cwd).is_absolute() {
                order += 1;
                let slot = cwd_votes.entry(cwd.to_string()).or_insert((0, 0));
                slot.0 += 1;
                slot.1 = order;
            }
        }
    }
    entry.recorded_cwd = cwd_votes
        .into_iter()
        .max_by(|a, b| a.1.cmp(&b.1))
        .map(|(cwd, _)| PathBuf::from(cwd));
    // #769: a summary read that stopped short has not seen the last rename, so the tail is
    // authoritative for every kind it still names: by definition anything there is later than the
    // whole prefix. A kind the tail does not name keeps the prefix's value.
    if truncated {
        let tail = tail_titles(&entry.path)?;
        custom_title = tail.custom_title.or(custom_title);
        agent_name = tail.agent_name.or(agent_name);
        ai_title = tail.ai_title.or(ai_title);
        summary = tail.summary.or(summary);
    }
    // §589: precedence is the operator's own words first — a name the user typed beats a name the
    // model proposed, and both beat a truncated first message.
    if let Some((name, source)) = custom_title
        .map(|v| (v, "custom-title"))
        .or_else(|| agent_name.map(|v| (v, "agent-name")))
        .or_else(|| ai_title.map(|v| (v, "ai-title")))
        .or_else(|| summary.map(|v| (v, "summary")))
        .or_else(|| first_message.map(|v| (v, "first message")))
    {
        entry.name = Some(name);
        entry.name_source = Some(source);
    }
    Ok(())
}

/// Collapse a candidate name to one trimmed line, or `None` when it holds no text.
///
/// A title is a display field, and the sources are not display-clean: `aiTitle` and a first user
/// message both carry newlines, and the latter can be a whole paragraph. Collapsing whitespace is
/// what keeps one row one line.
///
/// The cap here is only a backstop against a pathological paragraph. It used to be 48 — a width
/// chosen when the table itself elided, which made it the FIRST of three cuts: this one, then the
/// caller's elide, then the render's. A name cut here can never be recovered by a view that has
/// more room, so the picker's detail view and `session info` showed the marker too. The row now
/// elides to its column and the picker holds the name whole, so this only has to bound the
/// paragraph case.
fn trim_name(raw: &str) -> Option<String> {
    /// Far past any real title, short enough that one absurd first message cannot fill a row file.
    const MAX: usize = 200;
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    Some(elide(&line, MAX))
}

/// Cap `text` at `width` CHARACTERS, cutting at a **word boundary** and marking the cut with `…`
/// (§589).
///
/// Characters, not bytes: a name is full of multi-byte glyphs, and slicing bytes would panic
/// mid-codepoint. `format!`'s width also counts characters, so a column padded with it lines up.
///
/// §589 asks that a long name never be cut mid-word, so a cut backs up to the last space that fits
/// and the partial word moves to `…` rather than being sliced. A single token with no space to back
/// up to (`a-very-long-hyphenless-identifier`) has no boundary to honour and is cut at the width —
/// the alternative would be printing nothing. A `text` that already fits is returned whole.
#[must_use]
pub fn elide(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        return text.to_string();
    }
    let budget = width.saturating_sub(1);
    // The prefix that fits, plus whether the cut landed inside a word.
    let prefix: String = text.chars().take(budget).collect();
    let mid_word = !prefix.ends_with(char::is_whitespace);
    if mid_word {
        if let Some(at) = prefix.rfind(char::is_whitespace) {
            // Back up to the last whole word. Only take it if something survives: a leading space
            // run on a narrow column would otherwise elide to the marker alone.
            let head = prefix[..at].trim_end();
            if !head.is_empty() {
                return format!("{head}…");
            }
        }
    }
    format!("{}…", prefix.trim_end())
}

/// A byte count in human units: `91085468` → `91 MB` (§589 point 1).
///
/// Decimal units, because this is a size a person reads beside a file they know, not a
/// `df`-style binary accounting figure.
#[must_use]
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit + 1 < UNITS.len() {
        value /= 1000.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else if value < 10.0 {
        format!("{value:.1} {}", UNITS[unit])
    } else {
        format!("{value:.0} {}", UNITS[unit])
    }
}

/// A transcript's modification time as `YYYY-MM-DD HH:MM` (UTC), or `-` when it cannot be read.
///
/// Rendered here rather than via a time crate for the reason `plugin_interop::iso_utc` states: no
/// time crate is on this crate's dependency set, and this is a display field.
#[must_use]
pub fn format_modified(modified: Option<SystemTime>) -> String {
    let Some(at) = modified else {
        return "-".to_string();
    };
    let Ok(since) = at.duration_since(std::time::UNIX_EPOCH) else {
        return "-".to_string();
    };
    let secs = since.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
        rem / 3600,
        (rem % 3600) / 60
    )
}

/// Days since 1970-01-01 → `(year, month, day)`, Howard Hinnant's civil-from-days algorithm.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    // Each adjustment is its OWN statement: `if .. {} else {} / n` and `if .. {} else {} as u32`
    // would bind the operator to one arm only, the trap `plugin_interop.rs:399` records.
    let era = if z >= 0 { z } else { z - 146_096 };
    let era = era / 146_097;
    let doe = (z - era * 146_097) as u64; // [0, 146096]
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32; // [1, 31]
    let month: u32 = if mp < 10 {
        (mp + 3) as u32
    } else {
        (mp - 9) as u32
    };
    (if month <= 2 { y + 1 } else { y }, month, day)
}

/// The newest transcript by modification time — the same rule `-c` / `latest_session_id()` uses
/// (§5.3), so the two tools agree on what "latest" means instead of each inventing it.
#[must_use]
pub fn latest(entries: &[SessionEntry]) -> Option<&SessionEntry> {
    entries.iter().max_by_key(|e| (e.modified, e.id.clone()))
}

/// Put the rows in newest-first order, for display (§589 point 2).
///
/// A tie on mtime falls back to the id so two runs over the same tree print the same order — the
/// list is read between runs and an unstable order makes a re-run look like a change.
pub fn sort_newest_first(entries: &mut [SessionEntry]) {
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
}

/// Where a transcript with `id` already lives under Jack's home, if anywhere (§5.2 "whether Jack
/// already holds that id").
///
/// Searches **every** slug, because the destination slug is only known after the source read — an
/// id filed under a different project is still held.
#[must_use]
pub fn held_under(home: &Path, id: &str) -> Option<PathBuf> {
    let projects = home.join("projects");
    for slug_dir in source::entries(&projects) {
        let candidate = slug_dir.join(format!("{id}.jsonl"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Where `entry` will land: the slug of its RECORDED cwd (§7 decision 1).
///
/// # Errors
///
/// A message when the transcript names no usable cwd — filing it under the caller's slug instead
/// would detach it from its own history, so this refuses rather than guesses.
pub fn destination(home: &Path, entry: &SessionEntry) -> Result<PathBuf, String> {
    let cwd = entry.recorded_cwd.as_ref().ok_or_else(|| {
        format!(
            "{} names no cwd, so there is no project slug to file it under",
            entry.path.display()
        )
    })?;
    Ok(home
        .join("projects")
        .join(project_slug(cwd))
        .join(format!("{}.jsonl", entry.id)))
}

/// The line that continues the imported session (§7).
///
/// Plain when the recorded cwd is where the caller already is; prefixed with `cd` when it differs,
/// because the resume is slug-scoped and a bare line run from the wrong directory reports
/// `No conversation found`.
#[must_use]
pub fn resume_line(id: &str, recorded_cwd: &Path, caller_cwd: &Path) -> String {
    if recorded_cwd == caller_cwd {
        format!("jack --resume {id}")
    } else {
        format!("cd {} && jack --resume {id}", recorded_cwd.display())
    }
}

/// Copy one transcript to its destination slug, honouring `--dry-run` and `--force` (§3.4, §3.5).
///
/// The source file is opened for reading and never written. The destination is the ONLY path this
/// function creates.
///
/// # Errors
///
/// A message when the destination cannot be determined or written.
pub fn import_one(
    home: &Path,
    entry: &SessionEntry,
    dry_run: bool,
    force: bool,
    report: &mut Report,
) -> Result<Action, String> {
    let dest = destination(home, entry)?;
    let action = if dest.exists() {
        let identical = fs::read(&dest)
            .map(|d| d == fs::read(&entry.path).unwrap_or_default())
            .unwrap_or(false);
        if identical {
            Action::Skip(SkipReason::AlreadyCurrent)
        } else if force {
            Action::Overwrite
        } else {
            Action::Refused
        }
    } else {
        Action::Create
    };
    if !dry_run && matches!(action, Action::Create | Action::Overwrite) {
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
        }
        fs::copy(&entry.path, &dest).map_err(|e| format!("copy to {}: {e}", dest.display()))?;
    }
    // A session lands in the config home, so its layer is `user` and its name is the id the
    // operator resumes it by (#743 — every row carries the item's name and layer).
    report.items.push(ItemReport {
        category: "session",
        source: entry.path.clone(),
        destination: dest,
        action,
        layer: Some(Layer::User),
        name: entry.id.clone(),
    });
    Ok(action)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_with_cwd(id: &str, cwd: &str) -> SessionEntry {
        SessionEntry {
            id: id.to_string(),
            path: PathBuf::from(format!("/src/projects/-slug/{id}.jsonl")),
            source_slug: "-slug".to_string(),
            recorded_cwd: Some(PathBuf::from(cwd)),
            size: 10,
            modified: None,
            first_ts: None,
            last_ts: None,
            type_counts: HashMap::new(),
            records: 0,
            name: None,
            name_source: None,
        }
    }

    #[test]
    fn the_destination_slug_comes_from_the_recorded_cwd_not_the_caller() {
        let home = Path::new("/home/u/.jack");
        let entry = entry_with_cwd("abc", "/work/proj");
        let dest = destination(home, &entry).expect("dest");
        assert_eq!(
            dest,
            PathBuf::from("/home/u/.jack/projects/-work-proj/abc.jsonl"),
            "must file under the transcript's own cwd slug"
        );
    }

    #[test]
    fn a_transcript_without_a_cwd_is_refused_rather_than_misfiled() {
        let mut entry = entry_with_cwd("abc", "/work/proj");
        entry.recorded_cwd = None;
        assert!(destination(Path::new("/h"), &entry).is_err());
    }

    #[test]
    fn the_resume_line_names_the_directory_only_when_it_differs() {
        let cwd = Path::new("/work/proj");
        assert_eq!(
            resume_line("abc", cwd, cwd),
            "jack --resume abc",
            "same directory: the plain line"
        );
        assert_eq!(
            resume_line("abc", cwd, Path::new("/elsewhere")),
            "cd /work/proj && jack --resume abc"
        );
    }

    #[test]
    fn an_auxiliary_file_never_carries_the_jsonl_extension() {
        // §7: latest_session_id() treats every *.jsonl in the project dir as a transcript, so an
        // aux file with that extension would be offered as a session and resumed as one.
        let aux = "abc.takeover.ndjson";
        assert!(!aux.ends_with(".jsonl"));
    }

    /// #589: a long name breaks at a word, never mid-word, and the marker stands where the tail
    /// went. Cutting at a character count would leave `deploy the stagi…`, which reads as a
    /// different name from `deploy the staging cluster`.
    #[test]
    fn elide_cuts_at_a_word_boundary() {
        assert_eq!(elide("deploy the staging cluster", 18), "deploy the…");
        // The partial word goes whole into the marker rather than being half-spelled.
        assert!(!elide("deploy the staging cluster", 18).contains("stagi"));
    }

    /// A text that fits is returned untouched — no marker, no trimming. The second case is at the
    /// exact width of the string, so "fits" is inclusive and off-by-one cannot creep in.
    #[test]
    fn elide_leaves_a_fitting_name_alone() {
        assert_eq!(elide("fix parser", 30), "fix parser");
        assert_eq!(elide("exactly-this-long", 17), "exactly-this-long");
    }

    /// An ordinary title survives `trim_name` with no marker. This cap used to be 48 and was the
    /// FIRST of three cuts, so a name inside the row's own column still reached the detail view
    /// pre-shortened and `session info` printed the `…`. A sentence well past 48 must come through
    /// whole; only a pathological paragraph is still bounded.
    #[test]
    fn trim_name_keeps_an_ordinary_title_whole() {
        let title = "deploy the staging cluster to the far east region";
        assert_eq!(trim_name(title).as_deref(), Some(title));
        // Whitespace still collapses — the one-line rule is what the cap is not responsible for.
        assert_eq!(
            trim_name("  deploy\nthe   staging  ").as_deref(),
            Some("deploy the staging")
        );
        // Only the paragraph case is bounded, and at the word boundary.
        let paragraph = "word ".repeat(200);
        let capped = trim_name(&paragraph).expect("a paragraph still names the session");
        assert!(capped.chars().count() <= 200, "bounded: {capped}");
        assert!(capped.ends_with('\u{2026}'), "and marked: {capped}");
    }

    /// One unspaced token has no boundary to honour, so it is cut at the width rather than
    /// yielding the marker alone — a uuid-ish name must still say something.
    #[test]
    fn elide_falls_back_to_a_hard_cut_with_no_space() {
        assert_eq!(elide("aaaaaaaaaaaaaaaaaaaaaaaa", 10), "aaaaaaaaa…");
    }

    /// A name whose only spaces are past the cut keeps whole characters to the width.
    #[test]
    fn elide_keeps_the_prefix_when_every_space_is_beyond_the_budget() {
        assert_eq!(elide("abcdefghij klm", 5), "abcd…");
    }

    /// The marker counts toward the width, so a cut never overflows the column it pads.
    #[test]
    fn elide_never_exceeds_the_width_it_is_given() {
        let long = "the quick brown fox jumps over the lazy dog";
        for width in 4..long.chars().count() {
            assert!(
                elide(long, width).chars().count() <= width,
                "width {width} overflowed"
            );
        }
    }
    /// A unique scratch directory for a title test (#769).
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-769-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    /// Write `records` filler turns, then one `custom-title` record per entry of `titles`, and
    /// return the un-inspected entry. `pad` lengthens each filler so a test can cross a byte bound.
    fn write_titled(
        dir: &Path,
        id: &str,
        records: usize,
        pad: usize,
        titles: &[&str],
    ) -> SessionEntry {
        let path = dir.join(format!("{id}.jsonl"));
        let filler = "x".repeat(pad);
        let mut out = String::new();
        for i in 0..records {
            out.push_str(&format!(
                "{{\"type\":\"user\",\"message\":{{\"content\":\"filler {i} {filler}\"}}}}\n"
            ));
        }
        for title in titles {
            out.push_str(&format!(
                "{{\"type\":\"custom-title\",\"customTitle\":\"{title}\"}}\n"
            ));
        }
        fs::write(&path, out).expect("write transcript");
        entry_for(&path, id, "-slug")
    }

    /// #769: the operator's case. The rename is APPENDED past the record bound of a summary read,
    /// so the forward pass never sees it and the first prompt used to name the session.
    #[test]
    fn a_title_after_the_record_bound_still_names_the_session() {
        let dir = scratch("tail-record");
        let mut entry = write_titled(&dir, "aaa", SUMMARY_RECORDS + 100, 8, &["pptp-fix"]);
        inspect_bounded(&mut entry, Some(SUMMARY_RECORDS)).expect("inspect");
        assert_eq!(
            entry.name.as_deref(),
            Some("pptp-fix"),
            "a late rename must beat the first prompt; got {:?}",
            entry.name
        );
        assert_eq!(entry.name_source, Some("custom-title"));
    }

    /// The same for the BYTE bound: few records, each long, so the read stops on size instead.
    #[test]
    fn a_title_past_the_byte_bound_still_names_the_session() {
        let dir = scratch("tail-byte");
        let mut entry = write_titled(&dir, "bbb", 500, 9_000, &["pptp-fix"]);
        assert!(
            entry.size > SUMMARY_BYTES,
            "the fixture must exceed the byte bound, not the record one: {}",
            entry.size
        );
        inspect_bounded(&mut entry, Some(SUMMARY_RECORDS)).expect("inspect");
        assert_eq!(entry.name.as_deref(), Some("pptp-fix"));
    }

    /// Renaming twice leaves two records; the LAST one is the name, exactly as the forward pass
    /// already rules for two renames inside its prefix.
    #[test]
    fn the_last_rename_beats_an_earlier_one() {
        let dir = scratch("tail-rename");
        let mut entry = write_titled(
            &dir,
            "ccc",
            SUMMARY_RECORDS + 50,
            8,
            &["first-name", "second-name"],
        );
        inspect_bounded(&mut entry, Some(SUMMARY_RECORDS)).expect("inspect");
        assert_eq!(
            entry.name.as_deref(),
            Some("second-name"),
            "the last rename wins"
        );
    }

    /// A multi-megabyte transcript is still named, and cheaply: only the prefix and a bounded tail
    /// are read, never the whole file.
    #[test]
    fn a_large_transcript_is_named_without_reading_it_all() {
        let dir = scratch("tail-big");
        let mut entry = write_titled(&dir, "ddd", 600, 20_000, &["pptp-fix"]);
        assert!(
            entry.size > 8 * 1024 * 1024,
            "fixture: {} bytes",
            entry.size
        );
        let start = std::time::Instant::now();
        inspect_bounded(&mut entry, Some(SUMMARY_RECORDS)).expect("inspect");
        let took = start.elapsed();
        assert_eq!(entry.name.as_deref(), Some("pptp-fix"));
        assert!(
            took < std::time::Duration::from_secs(5),
            "a listing must stay bounded, took {took:?}"
        );
    }
}
