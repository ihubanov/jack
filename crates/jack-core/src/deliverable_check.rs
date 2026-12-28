//! #592: the **deliverable check** — the task's EXPLICIT deliverables are checked against the
//! workspace when the turn is about to be accepted, so a run that wrote nothing the task named does
//! not end on a pass.
//!
//! #822 removed the switch that armed it and the pre-emptive re-entry that went with it: seven days
//! of real logs held zero firings. What is left here is the part that enforces — the
//! stop gate's axis (E) arm in `agent.rs` reads this module's findings and blocks the ending on
//! them, which is the same disk fact the re-entry used to act on and the fact the verification gate
//! had already been blocking on (266 blocks in that same week, on the reason it exists for).
//!
//! ## The failure this exists for
//!
//! #592's analysis of the #711 A/B found 8 of 11 never-passed tasks where Jack's final answer
//! claimed completion and the run's own verification agreed — `verified=True` — while the trial
//! still failed, because the artifact the task named was never written. The stop gate and the
//! A.4 done-check both reason about **what the run did** (the call log, the criteria a judge or the
//! code chain could see). Neither looks at **what is on disk**, so a run that wrote nothing ends
//! `EndTurn` with `verified=true` and an answer that reads as done. This module is the one thing in
//! the tree that looks at the disk.
//!
//! ## What it may and may not check
//!
//! The operator's bound is absolute: **only what the prompt states**, and **never the graded tests
//! themselves**. So the extractor is deliberately narrow and mechanical, and it recognises only
//! four shapes:
//!
//! - an **output path** the prompt names, with an extension (`/app/out.txt`, `results.csv`,
//!   `./build/report.md`);
//! - a **required file name** named in a "write/save/produce/create/generate …" sentence;
//! - a **stated format** for one of those paths (`JSON`, `CSV`, `markdown`, …), which is the path's
//!   own extension made explicit;
//! - a **cleanliness statement** — "no leftover files in X", "does not leave temporary files" —
//!   which is the stated directory containing nothing beyond the deliverables named.
//!
//! A **numeric bar** ("accuracy at least 0.9") is extracted and *recorded*, but is **never** a
//! reason to re-enter: proving it means running the task's own acceptance check, which is the
//! graded test this module must not run. It is carried on the read-out so an operator can see the
//! run stated a bar this check could not settle, rather than being told the run was clean.
//!
//! Everything else — "make it fast", "clean up the code", "ensure correctness" — is not a
//! deliverable and is not extracted. An unextracted deliverable costs nothing; an invented one is a
//! false re-entry, which spends a turn and can lose a task that had already passed.
//!
//! ## Fail-open, and the refusal budget
//!
//! Every uncertainty resolves to **not unmet**: a file that cannot be read, a path that cannot be
//! resolved, a format that cannot be decided. Only two facts are certain enough to spend the run's
//! turn on — a **named file that does not exist or is empty**, and a **stated directory holding
//! something the prompt did not name**. The block draws on the run's own refusal budget
//! (`verify.max_refusals`), so a model that answers without writing the file is refused up to that
//! bound, the run then ends `prevented` rather than on `ok`, and the check can never withhold what
//! the model said.
//!
//! It is also **headless only**: an interactive user is reading the answer and can say "you did not
//! write the file", and `#596`'s construction says interactive behaviour must not move.

use std::path::{Path, PathBuf};

/// The format a deliverable was stated to have. Only formats this check can decide cheaply and
/// certainly are represented: a format it cannot parse would be a guess, and a guess is a false
/// re-entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    /// Machine-readable JSON — parseable whole, or one object per line (NDJSON).
    Json,
    /// Any other extension (`txt`, `csv`, `md`, …). Recorded, never content-checked: "parses as
    /// CSV" has no single definition, and a half-defined one is a false positive.
    Opaque,
}

impl Format {
    /// The format a path's extension states.
    #[must_use]
    pub fn from_path(path: &str) -> Self {
        match extension(path).as_deref() {
            Some("json") | Some("jsonl") | Some("ndjson") => Format::Json,
            _ => Format::Opaque,
        }
    }
}

/// One thing the prompt explicitly asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deliverable {
    /// A file the prompt named, which must exist and be non-empty.
    File {
        /// The path exactly as the prompt wrote it.
        path: String,
        /// The format the extension states, for the content check this check can decide.
        format: Format,
    },
    /// A directory the prompt said must have nothing left over: it may hold the deliverables the
    /// prompt itself named, and nothing else.
    Clean {
        /// The directory exactly as the prompt wrote it.
        dir: String,
    },
    /// A numeric bar the prompt stated. **Recorded, never enforced** — proving it means running the
    /// task's acceptance check, which is the graded test this module must not run.
    NumericBar {
        /// The sentence the bar came from, bounded.
        statement: String,
    },
}

/// Everything the prompt explicitly asked for, extracted once at the start of a run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskDeliverables {
    /// The items, in the order the prompt named them.
    pub items: Vec<Deliverable>,
}

/// Why one item was not met, and the sentence the model is handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unmet {
    /// The path or statement that was not satisfied.
    pub item: String,
    /// The concrete fact — "does not exist", "is empty", "holds 2 unnamed files".
    pub why: String,
}

impl Unmet {
    /// The one line the model sees for this item.
    #[must_use]
    pub fn line(&self) -> String {
        format!("- {} — {}", self.item, self.why)
    }
}

/// #1000: the two names the print-mode replay is driven by, spelled HERE rather than only in
/// `tests/` — the self-map scans a file's production region and never a test target, so a name
/// spelled solely under test can never reach the map and the pre-push self-map guard reds on it
/// (the #939 shape). `CORPUS_ENV` points at the collected requests, `OUT_ENV` at the per-request
/// demand dump the two arms are diffed through; the replay row reads both from here.
pub const CORPUS_ENV: &str = "JACK_1000_CORPUS";
/// The path the replay dumps its per-request demands to, so the two arms can be diffed by count.
pub const OUT_ENV: &str = "JACK_1000_OUT";

/// The extensions the extractor will treat as a deliverable. Deliberately a **closed** list: an
/// open "anything after a dot" rule picks up `e.g`, version strings and prose abbreviations, and
/// every one of those is a false re-entry.
const EXTENSIONS: &[&str] = &[
    "txt", "csv", "tsv", "json", "jsonl", "ndjson", "md", "html", "htm", "xml", "yaml", "yml",
    "toml", "ini", "cfg", "log", "py", "rs", "js", "ts", "c", "h", "cpp", "go", "rb", "sh", "sql",
    "png", "jpg", "jpeg", "gif", "svg", "pdf", "zip", "gz", "tar", "bin", "dat", "out", "pkl",
    "npy", "npz", "h5", "onnx", "wasm",
];

/// The verbs that make a named path an **output** rather than an input the prompt mentions.
///
/// "Read `/app/in.txt`" must not become a deliverable: the run was told to consume it, and a
/// missing input is the task's own premise, not the run's failure. Only a verb that means *produce*
/// counts, and it must appear near the path.
const OUTPUT_VERBS: &[&str] = &[
    "write",
    "writes",
    "written",
    "save",
    "saves",
    "saved",
    "produce",
    "produces",
    "produced",
    "create",
    "creates",
    "created",
    "generate",
    "generates",
    "generated",
    "output",
    "outputs",
    "store",
    "stores",
    "stored",
    "put",
    "place",
    "emit",
    "emits",
    "export",
    "exports",
    "dump",
    "dumps",
    "record",
    "records",
    "leave",
    "leaves",
];

/// The words a prohibition is built from. A verb in this list's shadow says the run did NOT
/// produce the thing (#779): "info.txt was not written by this run" is a statement about a path the
/// run left alone, and the helper's own wording is exactly the case that used to re-enter.
///
/// The contracted and non-`not` forms are here for the same reason (#779 M2): "cannot", "won't" and
/// "isn't" are negations the speaker wrote as one word, and "avoid"/"refrain" carry the prohibition
/// on the verb itself rather than through a `not` at all. Missing any one of them let the whole
/// #779 defect survive for that phrasing — the path stayed a deliverable and the gate demanded it.
const NEGATIONS: &[&str] = &[
    "not",
    "never",
    "no",
    "nothing",
    "none",
    "without",
    "dont",
    "don't",
    "cannot",
    "can't",
    "won't",
    "isn't",
    "wasn't",
    "didn't",
    "neither",
    "avoid",
    "avoids",
    "avoided",
    "avoiding",
    "refrain",
    "refrains",
    "refrained",
];

/// The phrases that state a directory must be left clean.
const CLEAN_MARKERS: &[&str] = &[
    "no leftover",
    "no leftover files",
    "without leaving",
    "does not leave",
    "do not leave",
    "must not leave",
    "no temporary files",
    "no temp files",
    "clean up any",
    "leave no",
    "nothing else in",
];

impl TaskDeliverables {
    /// Extract the explicit deliverables from a task statement.
    ///
    /// Pure and mechanical. It recognises the four shapes documented at the module head and
    /// nothing else; an ordinary prose task yields no items, which is the common case and must
    /// never block.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let mut items: Vec<Deliverable> = Vec::new();
        let lower = text.to_ascii_lowercase();

        // 1. Named output paths. Each candidate must carry a closed-list extension and have an
        //    OUTPUT verb within the same clause, so "read /app/in.txt" is not a deliverable.
        //
        //    #1000: two more refusals, both from the operator's own request. A word beginning with
        //    `-` is an option of a command; a word inside a command the request orders run is that
        //    command's argument. Neither is a file the run must deliver — and the clause rule alone
        //    could not see the second, because the request's own "report its output" puts an output
        //    verb in the very clause the quoted command sits in. The escapes the rule owes are in
        //    [`command_spans`]: a file the command writes itself, or one the request names again as
        //    a result outside a command.
        let spans = command_spans(text);
        for (start, raw) in tokens_with_offsets(text) {
            // Sentence punctuation is trimmed from the END only. Leading dots are preserved on
            // purpose: `./build/report.md` is a relative path, and trimming its dot would turn it
            // into an absolute one and resolve it against the filesystem root.
            let token = raw.trim_end_matches(['.', ':', '!', '?', '*', '#']);
            if token.is_empty() || token.len() > 200 {
                continue;
            }
            // #1000: an option, not a file. `--include=*.rs` carries an extension the closed list
            // accepts, so without this the check orders the run to create a file by that name.
            if token.starts_with('-') {
                continue;
            }
            // A path, not a URL or an email.
            if token.starts_with("http://") || token.starts_with("https://") || token.contains('@')
            {
                continue;
            }
            if !token.contains('/') && !token.contains('.') {
                continue;
            }
            if !has_known_extension(token) {
                continue;
            }
            // #1000: a word inside a command the request orders run is that command's argument,
            // unless the command writes it itself or the request names it again as a result
            // outside a command. See [`command_spans`].
            let inside = in_spans(&spans, start);
            // A command that writes the file itself IS the producer, so its output needs no output
            // verb: "`cat a b > all.txt` and report nothing" delivers `all.txt` all the same.
            let written = inside && written_by_span(&spans, text, start);
            if inside && !written && !named_outside(&lower, token, &spans) {
                continue;
            }
            // The clause around the token decides whether it is an output.
            if !written && !has_output_verb(&lower, token) {
                continue;
            }
            if items
                .iter()
                .any(|item| matches!(item, Deliverable::File { path, .. } if path == token))
            {
                continue;
            }
            items.push(Deliverable::File {
                path: token.to_string(),
                format: Format::from_path(token),
            });
        }

        // 2. Cleanliness statements, with the directory they name (if any).
        for marker in CLEAN_MARKERS {
            if let Some(at) = lower.find(marker) {
                if let Some(dir) = directory_named_after(text, at) {
                    if items.iter().any(|item| {
                        matches!(item, Deliverable::Clean { dir: existing } if existing == &dir)
                    }) {
                        continue;
                    }
                    items.push(Deliverable::Clean { dir });
                }
            }
        }

        // 3. Numeric bars. Recorded only — the read-out says the run claimed one, and this check
        //    does not run the acceptance surface that could prove it.
        for statement in numeric_bar_statements(text) {
            items.push(Deliverable::NumericBar { statement });
        }

        Self { items }
    }

    /// The items that are certainly unmet, checked concretely against the workspace.
    ///
    /// `root` is the session's working directory; an absolute path in the prompt ignores it. Every
    /// uncertainty resolves to **not unmet** (see the module docs): an unreadable file, an
    /// unresolvable path and an undecidable format are all silent here.
    #[must_use]
    pub fn unmet(&self, root: &Path) -> Vec<Unmet> {
        let mut unmet = Vec::new();
        // The deliverables the prompt itself named, by basename and parent, so the cleanliness
        // check can allow them.
        let named: Vec<PathBuf> = self
            .items
            .iter()
            .filter_map(|item| match item {
                Deliverable::File { path, .. } => Some(path.clone()),
                _ => None,
            })
            .map(PathBuf::from)
            .collect();

        for item in &self.items {
            match item {
                Deliverable::File { path, format } => {
                    let resolved = resolve(root, path);
                    match std::fs::metadata(&resolved) {
                        Ok(meta) if meta.is_dir() => {
                            // A directory where a file was named is met-or-not by the other arm;
                            // saying "does not exist" here would be wrong.
                        }
                        Ok(meta) if meta.len() == 0 => {
                            unmet.push(Unmet {
                                item: path.clone(),
                                why: "exists but is empty".to_string(),
                            });
                        }
                        Ok(_) => {
                            if *format == Format::Json && !parses_as_json(&resolved) {
                                unmet.push(Unmet {
                                    item: path.clone(),
                                    why: "exists but does not parse as JSON".to_string(),
                                });
                            }
                        }
                        // Not found, or unreadable. `NotFound` is the certain case; any other io
                        // error is a resolution failure and stays silent.
                        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                            unmet.push(Unmet {
                                item: path.clone(),
                                why: "does not exist".to_string(),
                            });
                        }
                        Err(_) => {}
                    }
                }
                Deliverable::Clean { dir } => {
                    let resolved = resolve(root, dir);
                    let Ok(entries) = std::fs::read_dir(&resolved) else {
                        // The directory does not exist (nothing was left behind, which satisfies
                        // the statement) or cannot be read. Fails open either way.
                        continue;
                    };
                    let mut strangers: Vec<String> = Vec::new();
                    for entry in entries.flatten() {
                        let name = entry.file_name();
                        let name = name.to_string_lossy().into_owned();
                        // Allow anything the prompt named as a deliverable in this very directory.
                        let allowed = named.iter().any(|named_path| {
                            named_path.file_name().and_then(|n| n.to_str()) == Some(name.as_str())
                                && path_parents_match(named_path, Path::new(dir))
                        });
                        if !allowed {
                            strangers.push(name);
                        }
                    }
                    strangers.sort();
                    if !strangers.is_empty() {
                        unmet.push(Unmet {
                            item: dir.clone(),
                            why: format!(
                                "holds {} item(s) the task did not name: {}",
                                strangers.len(),
                                strangers.join(", ")
                            ),
                        });
                    }
                }
                // Deliberately never unmet: see the module docs.
                Deliverable::NumericBar { .. } => {}
            }
        }
        unmet
    }

    /// **#722 (3a)**: [`Self::unmet`] plus the files the FINAL REPLY says it produced.
    ///
    /// `TaskDeliverables` is built from the opening prompt only (`with_deliverable_check`), so a
    /// path that appears for the first time in the closing reply was never checked: the run said
    /// "saved to `/tmp/x.csv`", no file existed, and the stop gate answered `ok`. A reply-named
    /// file is resolved against the same root, and skipped when the prompt already named that same
    /// resolved path — a reply saying "saved to out.txt" for a prompt that said `/work/out.txt` is
    /// one item, not two.
    ///
    /// Only `File` items are taken from the reply: its cleanliness or numeric prose is not a
    /// promise about the disk the way a named path is.
    #[must_use]
    pub fn unmet_with_reply(&self, root: &Path, reply: &str) -> Vec<Unmet> {
        let prompt_paths: Vec<PathBuf> = self
            .items
            .iter()
            .filter_map(|item| match item {
                Deliverable::File { path, .. } => Some(resolve(root, path)),
                _ => None,
            })
            .collect();
        let mut merged = self.clone();
        for item in TaskDeliverables::from_text(reply).items {
            let Deliverable::File { path, .. } = &item else {
                continue;
            };
            if prompt_paths.contains(&resolve(root, path)) || merged.items.contains(&item) {
                continue;
            }
            merged.items.push(item);
        }
        merged.unmet(root)
    }
}

/// The one line written when the check refuses, so an A/B can tell a run the check cleared from one
/// it blocked — the same reason `#640`'s seam logs its own tally.
///
/// #822 removed the switch and the pre-emptive re-entry, so this is no longer emitted on every
/// armed call: it is written by the stop gate's axis (E) arm (`agent.rs`), on the refusals only.
/// Its absence therefore means "looked and cleared", not "did not look".
#[must_use]
pub fn check_line(extracted: usize, unmet: &[Unmet]) -> String {
    format!(
        "deliverable-check: extracted={extracted} unmet={} action={}",
        unmet.len(),
        // Kept as a two-valued field rather than collapsed to `reenter`: the callers of this
        // function are the refusal paths today, but the reader of a log wants the vocabulary it
        // always had, and `action=accept` costs nothing to keep reading.
        if unmet.is_empty() {
            "accept"
        } else {
            "reenter"
        }
    )
}

/// The reason a stop-gate block carries when something the task asked for is not on disk.
#[must_use]
pub fn reentry_message(unmet: &[Unmet]) -> String {
    let mut out = String::from(
        "The task names deliverables that are not on disk. This is checked against the workspace, \
         not against your own summary of it:\n",
    );
    for item in unmet {
        out.push_str(&item.line());
        out.push('\n');
    }
    out.push_str(
        "\nCreate each of these now, then end the turn. If one of them is genuinely out of reach, \
         say plainly which one and why instead of claiming the task is complete.",
    );
    out
}

/// Resolve a prompt path against the session root. An absolute path is used as written.
fn resolve(root: &Path, path: &str) -> PathBuf {
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    }
}

/// The lowercase extension of a path, if it has one.
fn extension(path: &str) -> Option<String> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let (_, ext) = file.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 8 {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// Whether a token ends in an extension the extractor accepts.
fn has_known_extension(token: &str) -> bool {
    extension(token).is_some_and(|ext| EXTENSIONS.contains(&ext.as_str()))
}

/// Every candidate token with its byte offset in `text`.
///
/// The offset is what the `#1000` span rules are decided on, so the split is done here rather than
/// inline in the extractor: a `str::split` gives no offsets, and re-deriving one by adding up the
/// widths of the pieces is wrong the moment a separator is two bytes (nothing here is, but the
/// invariant is worth keeping local rather than resting on the separator set).
fn tokens_with_offsets(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    for (at, byte) in bytes.iter().enumerate() {
        let split = byte.is_ascii_whitespace()
            || matches!(byte, b',' | b';' | b'(' | b')' | b'"' | b'\'' | b'`');
        if split || at + 1 == bytes.len() {
            let end = if split { at } else { at + 1 };
            if end > start {
                out.push((start, &text[start..end]));
            }
            start = at + 1;
        }
    }
    out
}

/// Whether a backquoted text READS as a command — the operator's test, and the whole of the
/// boundary: backquotes are used for the commonest real deliverable too ("write the result to
/// `out.json`"), so the span rule may not swallow every one of them.
///
/// A span is a command when either
/// * the words right before it ORDER the run to run it (`run`, `execute`, `the command`) — the
///   `run `python3 gen.py`` and `execute the command `…`` forms, where the ordering is explicit
///   whatever the span looks like; or
/// * it has **more than one word** and its **first word is not itself a file name or path**
///   (`cat a.txt`, `python3 run.py x` are commands; `out.json`, `src/a.py`, `/app/result.txt` are
///   names, one word, and stay deliverables even in backquotes).
///
/// `before` is the text preceding the opening backtick, for the ordering test.
fn reads_as_command(span: &str, before: &str) -> bool {
    let span = span.trim();
    if span.is_empty() {
        return false;
    }
    // An explicit order to run it. `split_whitespace().next_back()` is the word immediately before
    // the backtick; "the command" is the two-word form the operator also names.
    let lead = before.trim_end();
    let last = lead.split_whitespace().next_back().unwrap_or("");
    if matches!(
        last.to_ascii_lowercase().as_str(),
        "run" | "execute" | "runs" | "executes"
    ) {
        return true;
    }
    if lead.to_ascii_lowercase().ends_with("the command") {
        return true;
    }
    // Otherwise: more than one word, and the first is not a name. A first word carrying a path
    // separator or a closed-list extension is a file, so the whole span is a name, not a command.
    let mut words = span.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    if words.next().is_none() {
        return false;
    }
    !(first.contains('/') || first.contains('.') || has_known_extension(first))
}

/// The byte spans of the commands a request ORDERS the run to run.
///
/// #1000: a word inside one of these is the command's own argument. The request's sentence around
/// them ("report its output verbatim") supplies an output verb for every one of them, so the clause
/// rule alone reads a command's input operand as a file the run must create — which is how
/// `--include=*.rs` came to be demanded, and why the model eventually created a file by that name.
///
/// Two shapes, both the operator's: a **backquoted** run that [`reads_as_command`], and everything
/// after a **`command:`** to the end of its line. Deliberately narrow — a bare mention of a command
/// name is not a span, and neither is a backquoted FILE name, or ordinary prose would swallow its
/// own deliverables.
///
/// The escapes are the two callers apply: [`written_by_span`] (the command writes the file itself)
/// and [`named_outside`] (the request names the same file as a result elsewhere).
fn command_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    // Backquoted runs, in pairs — but only the ones that READ as a command, because the commonest
    // real deliverable is spelled inside backquotes too ("write the result to `out.json`"), and
    // taking every span would clear it. [`reads_as_command`] is the operator's test for that.
    let mut from = 0usize;
    let mut open: Option<usize> = None;
    for (at, byte) in text.bytes().enumerate() {
        if byte != b'`' || at < from {
            continue;
        }
        match open {
            None => open = Some(at + 1),
            Some(start) => {
                if reads_as_command(&text[start..at], &text[..start]) {
                    spans.push((start, at));
                }
                open = None;
            }
        }
        from = at + 1;
    }
    // An introducer — `command:`, or the `verbatim:` the operator's own request uses — takes the
    // rest of its line as the command. Both ends are searched; `extend` because a request may use
    // either or both.
    let lower = text.to_ascii_lowercase();
    for introducer in ["command:", "verbatim:"] {
        let mut at = 0usize;
        while let Some(rel) = lower[at..].find(introducer) {
            let start = at + rel + introducer.len();
            let end = text[start..]
                .find('\n')
                .map_or(text.len(), |newline| start + newline);
            if end > start {
                spans.push((start, end));
            }
            at = start;
            if at >= text.len() {
                break;
            }
        }
    }
    spans
}

/// Whether a token starting at `at` is inside one of `spans`.
fn in_spans(spans: &[(usize, usize)], at: usize) -> bool {
    spans.iter().any(|(start, end)| at >= *start && at < *end)
}

/// Whether the command the word at `at` belongs to writes a file itself — `> file`, `-o file`,
/// `tee file`.
///
/// The escape that keeps the span rule from clearing a request whose own command IS the producer:
/// `cat a.txt b.txt > all.txt` does deliver `all.txt`, so it must stay a deliverable.
fn written_by_span(spans: &[(usize, usize)], text: &str, at: usize) -> bool {
    let Some((start, _end)) = spans
        .iter()
        .find(|(start, end)| at >= *start && at < *end)
        .copied()
    else {
        return false;
    };
    // The word immediately before the token, within the span.
    let prev = text[start..at].split_whitespace().next_back().unwrap_or("");
    // `> all.txt`, and the `2>`/`>>` forms of the same thing.
    if prev.ends_with('>') {
        return true;
    }
    // `tee all.txt`, and `-o all.txt` / `--output all.txt`.
    matches!(prev, "tee" | "-o" | "--output")
}

/// Whether `token` appears again in `text` OUTSIDE every command span — the other escape.
///
/// "…`wc -c data.csv`. Then put the count in data.csv" orders a command that only reads the file,
/// and then names the same file as the result. The second mention is outside the command, so the
/// path is a deliverable and must not be cleared by the span rule.
fn named_outside(lower: &str, token: &str, spans: &[(usize, usize)]) -> bool {
    let needle = token.to_ascii_lowercase();
    if needle.is_empty() {
        return false;
    }
    let mut from = 0usize;
    while let Some(rel) = lower[from..].find(&needle) {
        let at = from + rel;
        if !in_spans(spans, at) {
            return true;
        }
        from = at + needle.len();
    }
    false
}

/// Whether an OUTPUT verb appears in the same clause as `token`.
///
/// The clause bound is what keeps "read the input at /app/in.csv, then write /app/out.json" from
/// making both paths deliverables: the sentence is cut at the nearest clause separator on either
/// side of the token, and the verb must fall inside that cut.
///
/// The cut is over **sentence punctuation only** — see [`clause_bounds`] for why a dot inside a
/// path or file token is not one.
///
/// **Every** occurrence of the token is examined, not just the first (#779 M1). A path named twice
/// — "Do not read info.txt, write info.txt" — has its prohibition in the first clause and its real
/// output verb in the second; stopping at the first occurrence read only the prohibition and
/// dropped a path the brief genuinely orders written. `verify.rs::mentioned_as_output` scans the
/// same way for the same reason.
fn has_output_verb(lower: &str, token: &str) -> bool {
    let needle = token.to_ascii_lowercase();
    // #825 L1: the loop below advances `from` by `needle.len()`, which is 0 for an empty needle, so
    // it would never make progress and never terminate. The extractor's own `token.is_empty()`
    // guard is 250 lines away; the invariant is made local here so the function is safe alone.
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(idx) = lower[from..].find(&needle) {
        let at = from + idx;
        let (clause_start, clause_end) = clause_bounds(lower.as_bytes(), at, at + needle.len());
        let clause = &lower[clause_start..clause_end];
        let words: Vec<&str> = clause
            .split(|c: char| !c.is_alphanumeric() && c != '\'')
            .filter(|word| !word.is_empty())
            .collect();
        if words
            .iter()
            .enumerate()
            .any(|(i, word)| OUTPUT_VERBS.contains(word) && !is_negated(&words, i))
        {
            return true;
        }
        from = at + needle.len();
    }
    false
}

/// Whether the verb at `at` is negated by a negation just before it (#779).
///
/// A negated output verb says the thing was NOT produced — "info.txt was not written by this run",
/// "Nothing was written to info.txt" — so the path is a thing the run left alone, not a deliverable.
/// The window is one intervening word, which covers a negation carried in on an auxiliary ("was not
/// written", "were never written") while leaving "do not forget to write out.txt" as an output: two
/// words sit between that negation and the verb, and the writing is real.
fn is_negated(words: &[&str], at: usize) -> bool {
    let from = at.saturating_sub(2);
    words[from..at].iter().any(|word| NEGATIONS.contains(word))
}

/// The clause around `text[from..to]`, as byte bounds into `text`.
///
/// The separators are sentence punctuation — `\n`, `;`, `,`, `.` — and the one exclusion is
/// `#592`'s fix: **a dot inside a path or file token is not punctuation**. Cutting at it put
/// `results/summary.json` in a clause that ended at its own extension dot, so the whole clause read
/// `results/summary` and the output verb one word later was outside the bound: the prompt yielded
/// no deliverable at all, and the check could never fire on it. The same defect would hide an
/// `/app/out.txt`-shaped deliverable whenever that path's own dot was the nearest one to it.
///
/// `from`/`to` are the token itself, so a token that *starts* with a dot (`./build/report.md`) is
/// never mistaken for a boundary: the scan begins outside the token on both sides.
fn clause_bounds(bytes: &[u8], from: usize, to: usize) -> (usize, usize) {
    let mut start = 0;
    let mut i = from;
    while i > 0 {
        i -= 1;
        if is_clause_separator(bytes, i) {
            start = i + 1;
            break;
        }
    }
    let mut end = bytes.len();
    let mut j = to.min(bytes.len());
    while j < bytes.len() {
        if is_clause_separator(bytes, j) {
            end = j;
            break;
        }
        j += 1;
    }
    (start, end)
}

/// Whether the byte at `at` is a clause separator.
///
/// Every separator is ASCII, so a bound found this way is always a `str` char boundary.
fn is_clause_separator(bytes: &[u8], at: usize) -> bool {
    match bytes[at] {
        b'\n' | b';' | b',' => true,
        b'.' => !is_inside_token(bytes, at),
        _ => false,
    }
}

/// A `.` with an alphanumeric character on **both** sides is inside a token — `summary.json`,
/// `model.bin`, `out.txt` — and never a sentence boundary. A dot at the end of a word (`step.`, or
/// `out.txt.` at the end of a sentence) has a space or the end of the text after it, so it stays a
/// separator.
fn is_inside_token(bytes: &[u8], at: usize) -> bool {
    at > 0
        && at + 1 < bytes.len()
        && bytes[at - 1].is_ascii_alphanumeric()
        && bytes[at + 1].is_ascii_alphanumeric()
}

/// The directory a cleanliness statement names, if it names one.
///
/// Kept narrow: only a path-shaped token following the marker counts, because "no leftover files"
/// with no directory is a statement this check cannot verify concretely and must stay silent on.
fn directory_named_after(text: &str, marker_at: usize) -> Option<String> {
    let tail = &text[marker_at..];
    let window = &tail[..tail.len().min(200)];
    for raw in window.split_whitespace() {
        let token = raw.trim_matches(|c: char| {
            matches!(
                c,
                ',' | ';' | '(' | ')' | '"' | '\'' | '`' | ':' | '!' | '?' | '.'
            )
        });
        if token.is_empty() || token.len() > 200 {
            continue;
        }
        // A directory: absolute, or explicitly relative. A bare word is a prose noun ("files").
        if token.starts_with('/') || token.starts_with("./") || token.starts_with("../") {
            return Some(token.to_string());
        }
    }
    None
}

/// The numeric-bar statements a prompt makes. Recorded for the read-out, never enforced.
fn numeric_bar_statements(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    for marker in [
        "at least",
        "or more",
        "or better",
        "no less than",
        "minimum",
        ">=",
    ] {
        let mut from = 0;
        while let Some(rel) = lower[from..].find(marker) {
            let at = from + rel;
            let start = lower[..at].rfind(['.', '\n']).map_or(0, |i| i + 1);
            let end = lower[at..]
                .find(['.', '\n'])
                .map_or(lower.len(), |i| at + i);
            let sentence = text[start..end].trim();
            // A bar carries a number. "at least try" is not one.
            if !sentence.is_empty()
                && sentence.len() <= 300
                && sentence.chars().any(|c| c.is_ascii_digit())
                && !found.iter().any(|s: &String| s == sentence)
            {
                found.push(sentence.to_string());
            }
            from = at + marker.len();
            if from >= lower.len() {
                break;
            }
        }
    }
    found
}

/// Whether a file parses as JSON — whole, or one object per line (NDJSON).
///
/// The line fallback exists because "JSON output" in a task often means NDJSON, and a strict
/// whole-file parse would refuse a correct file. A file that parses either way is accepted.
fn parses_as_json(path: &Path) -> bool {
    let Ok(bytes) = std::fs::read(path) else {
        // Unreadable is not the same as wrong: fails open.
        return true;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    if serde_json::from_str::<serde_json::Value>(text).is_ok() {
        return true;
    }
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    !lines.is_empty()
        && lines
            .iter()
            .all(|line| serde_json::from_str::<serde_json::Value>(line).is_ok())
}

/// Whether a named deliverable's parent is the stated directory.
fn path_parents_match(named: &Path, dir: &Path) -> bool {
    match (named.parent(), dir.file_name()) {
        // A bare filename in the prompt (`out.txt`) belongs to whatever directory the prompt
        // discussed, so a basename match is enough.
        (Some(parent), _) if parent.as_os_str().is_empty() => true,
        (Some(parent), Some(dir_name)) => {
            parent.file_name() == Some(dir_name) || parent.ends_with(dir)
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        static SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("jack-592-{label}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn an_output_path_is_extracted_and_an_input_path_is_not() {
        let task = TaskDeliverables::from_text(
            "Read the input at /app/in.csv, then write the summary to /app/out.txt.",
        );
        let paths: Vec<&str> = task
            .items
            .iter()
            .filter_map(|item| match item {
                Deliverable::File { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(paths, vec!["/app/out.txt"], "only the produced path counts");
    }

    #[test]
    fn a_dot_inside_a_filename_is_not_a_clause_boundary() {
        // #592's second failure, in the extractor: the clause used to be cut at the nearest `.`,
        // and `results/summary.json` contains one, so the clause ended at its own extension — the
        // output verb one word later fell outside the bound and the prompt yielded NOTHING. This is
        // the smoke's own prompt, and it is the case that made the bench read INCONCLUSIVE.
        for text in [
            "Reply DONE with one short line and write results/summary.json before you do.",
            "Write the report into summary.json.",
            "Save the answer as /app/out.txt.",
            "Write the model to model.bin.",
            "Produce the table at ./build/report.md.",
            // The bench's own grit: a host-qualified and a hyphen/space-containing path. Both are
            // single-token closed-extension paths, so both must survive the clause rule — the
            // second is what a naive space split would have halved into `final` and `report.jsonl`.
            "Store the digest at db.internal/state.json once it is complete.",
            "Emit the run's log as out/final-report.jsonl for the grader.",
        ] {
            let task = TaskDeliverables::from_text(text);
            let paths: Vec<&str> = task
                .items
                .iter()
                .filter_map(|item| match item {
                    Deliverable::File { path, .. } => Some(path.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                paths.len(),
                1,
                "{text:?} names exactly one deliverable, got {paths:?}"
            );
        }
        // The prompt shape the #592 smoke actually sends: the path is named at the END, so the dot
        // it carries is the last one, and no verb-free clause may hide it.
        let task = TaskDeliverables::from_text(
            "Reply DONE with one short line. Do not create any file, do not run any command, and do \
             not use any tool -- the file results/summary.json will be written by another step.",
        );
        assert!(
            task.items
                .iter()
                .any(|item| matches!(item, Deliverable::File { path, .. }
                    if path == "results/summary.json")),
            "the smoke's own prompt must extract its deliverable: {:?}",
            task.items
        );
    }

    #[test]
    fn a_sentence_period_still_ends_the_clause() {
        // The other direction of the same rule: a real sentence boundary must still cut, or
        // "Read /app/in.txt" in the NEXT sentence would inherit this one's output verb.
        let task = TaskDeliverables::from_text(
            "Write the summary to /app/out.txt. Read the input at /app/in.csv.",
        );
        let paths: Vec<&str> = task
            .items
            .iter()
            .filter_map(|item| match item {
                Deliverable::File { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            paths,
            vec!["/app/out.txt"],
            "the period between the sentences must still bound the clause"
        );
        // And an abbreviation is never a deliverable in its own right: `e.g` passes the
        // dot-token test but carries no known extension, so the closed extension list refuses it
        // before any clause bound is consulted.
        let task =
            TaskDeliverables::from_text("Save a sample, e.g. a row of the table, for review.");
        assert!(
            !task
                .items
                .iter()
                .any(|item| matches!(item, Deliverable::File { path, .. } if path.contains("e.g"))),
            "`e.g.` is prose, not a deliverable: {:?}",
            task.items
        );
    }

    /// The `File` paths an extraction yields.
    fn files_of(items: &[Deliverable]) -> Vec<String> {
        items
            .iter()
            .filter_map(|item| match item {
                Deliverable::File { path, .. } => Some(path.clone()),
                _ => None,
            })
            .collect()
    }

    /// #779, from the operator's tg-setup helper at 06:29Z: the brief said "do not read the
    /// project's info.txt (it holds secrets)", and the helper's reply named that file ONLY to
    /// restate the prohibition — the (A) check then ordered it to "serve and fetch" a secrets file
    /// the brief had barred, and the run spent extra rounds arguing.
    ///
    /// `verify.rs` was fixed for this (#792) but this extractor was not: it has no prohibition
    /// test, so any wording that carries an output verb near the path makes a secrets file a
    /// deliverable. The helper's own sentences below are the reproduction.
    #[test]
    fn a_path_the_reply_names_only_as_not_touched_is_not_a_deliverable() {
        for line in [
            "`info.txt` was not exercised by this run, and it will not be.",
            "No read of `info.txt` appears anywhere.",
            "info.txt was not written by this run.",
            "Nothing was written to info.txt.",
            "info.txt is untouched.",
            "The secrets in info.txt were never written out.",
            // The contracted and non-`not` prohibitions (#779 M2). Each carries a real output
            // verb under the negation, so each one reddens without its word in `NEGATIONS` — the
            // three lines above that hold no output verb at all cannot.
            "info.txt cannot be written by this run.",
            "avoid any write of info.txt.",
            "we won't write info.txt.",
            "info.txt isn't written by this run.",
        ] {
            let got = files_of(&TaskDeliverables::from_text(line).items);
            assert!(
                !got.iter().any(|path| path.contains("info.txt")),
                "{line:?} names it only as not-touched, got {got:?}"
            );
        }
        // The other direction: a genuine output brokered by the same sentence stays a deliverable,
        // and a file named twice — once under a prohibition, once as a target — stays one too.
        let both = TaskDeliverables::from_text("Do not read info.txt, write the report to out.md.");
        assert_eq!(files_of(&both.items), vec!["out.md".to_string()]);
        let twice = TaskDeliverables::from_text(
            "Do not read info.txt (it holds secrets); write the summary to summary.md.",
        );
        assert_eq!(files_of(&twice.items), vec!["summary.md".to_string()]);
        // The same path twice — prohibited in the first clause, ordered written in the second.
        // Only the FIRST occurrence's clause used to be read, so the target was never seen (#779
        // M1). `verify.rs::mentioned_as_output` already scans every occurrence; this mirrors it.
        let twice_same = TaskDeliverables::from_text("Do not read info.txt, write info.txt");
        assert_eq!(files_of(&twice_same.items), vec!["info.txt".to_string()]);
        // The companion to the line above (#825 L3): the same-path-twice case only covered the
        // fail-open side. When EVERY occurrence is under a negation the path must stay out, or the
        // loop in `has_output_verb` could be "fixed" into always answering yes for a repeated token.
        let negated_twice =
            TaskDeliverables::from_text("Do not read info.txt, do not write info.txt");
        assert!(
            files_of(&negated_twice.items).is_empty(),
            "a path negated at every occurrence must stay out, got {:?}",
            negated_twice.items
        );
    }

    /// #825 L1: `has_output_verb` advances `from` by `needle.len()` after each hit, so an empty
    /// needle never advances `from` and the loop never terminates once the first clause holds no
    /// output verb. The `token.is_empty()` guard at the extractor is 250 lines away, so the
    /// invariant is pinned here, at the function. The text deliberately carries NO output verb:
    /// with one the loop returns on the first pass and hides the spin.
    ///
    /// A hang is the failure mode, so this test must stay fast: it runs in-process with no display,
    /// no temp files and no I/O. On the unfixed tree it must be killed by a timeout.
    #[test]
    fn an_empty_needle_terminates_instead_of_spinning() {
        assert!(!has_output_verb("the quick brown fox", ""));
        // And the answer is the empty-needle contract (`false`), not merely "did not hang".
        assert!(!has_output_verb("write the summary to out.txt", ""));
    }

    #[test]
    fn ordinary_prose_names_nothing() {
        for text in [
            "make the build faster without changing behavior",
            "refactor this module so it is easier to read",
            "fix the failing test",
            "",
        ] {
            let task = TaskDeliverables::from_text(text);
            assert!(
                task.items.is_empty(),
                "{text:?} must extract nothing, got {:?}",
                task.items
            );
        }
    }

    #[test]
    fn a_url_and_an_email_are_not_paths() {
        let task = TaskDeliverables::from_text(
            "Write the results to /app/out.json and mention https://example.com/x.json in passing.",
        );
        let paths: Vec<&str> = task
            .items
            .iter()
            .filter_map(|item| match item {
                Deliverable::File { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(paths, vec!["/app/out.json"]);
    }

    #[test]
    fn a_missing_named_file_is_unmet_and_a_present_one_is_not() {
        let root = scratch("present");
        let task = TaskDeliverables::from_text("write the answer to out.txt");
        let unmet = task.unmet(&root);
        assert_eq!(unmet.len(), 1, "{unmet:?}");
        assert!(unmet[0].why.contains("does not exist"), "{unmet:?}");

        std::fs::write(root.join("out.txt"), b"done\n").expect("write");
        assert!(task.unmet(&root).is_empty(), "a written file is met");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_empty_file_is_unmet() {
        let root = scratch("empty");
        std::fs::write(root.join("out.txt"), b"").expect("write");
        let task = TaskDeliverables::from_text("write the answer to out.txt");
        let unmet = task.unmet(&root);
        assert_eq!(unmet.len(), 1, "{unmet:?}");
        assert!(unmet[0].why.contains("empty"), "{unmet:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stated_json_file_must_parse_whole_or_per_line() {
        let root = scratch("json");
        let task = TaskDeliverables::from_text("save the rows to rows.json");
        std::fs::write(root.join("rows.json"), b"{\"a\":1}\n{\"a\":2}\n").expect("write");
        assert!(
            task.unmet(&root).is_empty(),
            "NDJSON is a correct .json here: {}",
            "a strict whole-file parse would refuse it"
        );

        std::fs::write(root.join("rows.json"), b"not json at all\n").expect("write");
        let unmet = task.unmet(&root);
        assert_eq!(unmet.len(), 1, "{unmet:?}");
        assert!(unmet[0].why.contains("JSON"), "{unmet:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_stated_clean_directory_allows_the_named_deliverable_and_flags_strangers() {
        let root = scratch("clean");
        let task =
            TaskDeliverables::from_text("write /app/out.txt and leave no leftover files in /app");
        // `/app` cannot exist here; use the root as `/app` by writing the prompt relatively.
        let task = TaskDeliverables {
            items: task
                .items
                .into_iter()
                .map(|item| match item {
                    Deliverable::File { path, format } => Deliverable::File {
                        path: path.replace("/app/", ""),
                        format,
                    },
                    Deliverable::Clean { .. } => Deliverable::Clean {
                        dir: ".".to_string(),
                    },
                    other => other,
                })
                .collect(),
        };
        std::fs::write(root.join("out.txt"), b"done\n").expect("write");
        assert!(
            task.unmet(&root).is_empty(),
            "the named deliverable is allowed: {:?}",
            task.unmet(&root)
        );

        std::fs::write(root.join("scratch.bin"), b"junk").expect("write");
        let unmet = task.unmet(&root);
        assert_eq!(unmet.len(), 1, "{unmet:?}");
        assert!(unmet[0].why.contains("scratch.bin"), "{unmet:?}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_numeric_bar_is_recorded_but_never_unmet() {
        let root = scratch("bar");
        let task = TaskDeliverables::from_text(
            "write the report to report.md and reach an accuracy of at least 0.9",
        );
        assert!(
            task.items
                .iter()
                .any(|item| matches!(item, Deliverable::NumericBar { .. })),
            "the bar is recorded: {:?}",
            task.items
        );
        std::fs::write(root.join("report.md"), b"# report\n").expect("write");
        assert!(
            task.unmet(&root).is_empty(),
            "a bar is never a re-entry reason: {:?}",
            task.unmet(&root)
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_undecidable_directory_stays_silent() {
        let root = scratch("nodir");
        let task = TaskDeliverables::from_text("leave no leftover files in /nonexistent-dir-592");
        assert!(
            task.unmet(&root).is_empty(),
            "an absent directory satisfies the statement, and an unreadable one must not block"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_reentry_message_names_every_unmet_item() {
        let message = reentry_message(&[
            Unmet {
                item: "/app/out.txt".to_string(),
                why: "does not exist".to_string(),
            },
            Unmet {
                item: "/app".to_string(),
                why: "holds 1 item(s) the task did not name: junk.bin".to_string(),
            },
        ]);
        assert!(message.contains("/app/out.txt"), "{message}");
        assert!(message.contains("junk.bin"), "{message}");
        // The escape hatch, in the message's own words: a task can name something genuinely out of
        // reach, and a run that says which one and why must not be punished for it.
        assert!(
            message.contains("out of reach"),
            "the escape hatch is stated: {message}"
        );
    }
}
