//! The `Read` tool (issue #39).
//!
//! Implements `docs/spec/tools/read-glob.md` §1 (jack-spec #46). Observable contract:
//!
//! - `tool_result.content` is `cat -n`-numbered (`<n>\t<line>`), line numbers from `offset`.
//! - `toolUseResult.file.content` is the **raw** slice (no numbers); `numLines`/`totalLines`
//!   count the phantom line after a trailing newline (the observed off-by-one — reproduced).
//! - missing file → `File does not exist. Note: your current working directory is <cwd>.`
//! - empty file → a warning `<system-reminder>` as content (not an error).
//!
//! ## Not byte-pinned here
//!
//! The **trailing `<system-reminder>` block** the observed harness appends to a successful read is
//! elided (`…`) in the spec itself, so it is **not reproduced** below (documented, not faked).
//! Read of a directory/binary/symlink and the >size truncation threshold remain open (§3).

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::ledger::{self, ReadLedger};
use crate::notebook;
use crate::outside_read::SessionScope;
use crate::{Outcome, Tool, ToolContext};

/// Default cap on lines returned (observed description: "reads up to 2000 lines").
///
/// The description's "up to N lines" is generated from **this** value (#304), so the guidance
/// cannot promise a cap the reader does not enforce.
pub(crate) const DEFAULT_LIMIT: usize = 2000;

/// Maximum PDF pages per request — the schema's `pages` limit and the description's "Maximum N
/// pages per request" are generated from the same value (#304).
pub(crate) const PDF_MAX_PAGES: usize = 20;

/// Whether the tool numbers its output (`cat -n` format). The `Edit` description's line-prefix
/// guidance is generated from this flag (#304), so the two tools cannot disagree.
pub(crate) const LINE_PREFIX: bool = true;

/// The `Read` tool. Records each successfully-read path in the session ledger so `Edit`/`Write`
/// can enforce the read-before-edit precondition, and consults that same ledger for the paths this
/// session's own tools wrote (#680).
pub struct Read {
    ledger: ReadLedger,
    /// #680: what this instance admits outside the workspace — the pre-#680 rule plus the two
    /// narrow widenings ([`SessionScope`]). A `Read::new` in a test carries the closed form, so it
    /// behaves exactly as it did before this issue.
    scope: SessionScope,
    description: String,
}

impl Read {
    /// A `Read` tool described for the captured environment.
    ///
    /// Session code builds the tool with [`Self::with_env`] so the guidance matches the model's
    /// vision bridge and the reader's configured limits.
    #[must_use]
    pub fn new(ledger: ReadLedger) -> Self {
        Self::with_env(ledger, &crate::description::DescriptionEnv::captured())
    }

    /// A `Read` tool whose description is rendered for `env`.
    #[must_use]
    pub fn with_env(ledger: ReadLedger, env: &crate::description::DescriptionEnv) -> Self {
        Self::with_scope(ledger, env, SessionScope::in_scope_only())
    }

    /// A `Read` tool whose description is rendered for `env`, admitting what `scope` admits
    /// (#680).
    ///
    #[must_use]
    pub fn with_scope(
        ledger: ReadLedger,
        env: &crate::description::DescriptionEnv,
        scope: SessionScope,
    ) -> Self {
        Self {
            ledger,
            scope,
            description: crate::description::read(env),
        }
    }

    /// Record `path` as read WHOLE, so a later `Edit` of any line and any `Write` is licensed (#41).
    ///
    /// This is now the whole-file claim specifically; a read that showed less goes through
    /// [`Self::record_shown`] and records only its window. The sites that still call this are the
    /// ones with no line to narrow over: a PDF (no text is shown at all), a binary, an empty file,
    /// and an over-budget image.
    ///
    /// #889: **every read the scope gate allowed is recorded**, including one outside the session
    /// scope. The gate has already run and returned by the time this is reached — all six call
    /// sites sit below it — so reaching here IS the permission. `Edit`/`Write` have no scope gate of
    /// their own: they refuse an out-of-workspace file precisely because the `Read` that would have
    /// licensed it was refused, and the ledger is their only licence (#41, §1).
    ///
    /// #680 chose the narrower rule — record only what the pre-#680 scope admitted — to keep the
    /// WRITE surface from widening as a side effect of widening the READ one. Reproduced, that
    /// narrower rule contradicts the gate it sits behind: the #680 switch, a `--add-dir` root, the
    /// created set and the scratch remap all let a read THROUGH, and every one of those reads then
    /// produced a file no `Edit` could touch. Symmetrically, an out-of-scope directory the operator
    /// added was readable and permanently uneditable — the #780 scratch complaint one level out.
    ///
    /// So the licence now follows the read, and the widening is stated in the `--debug` log rather
    /// than silent: an out-of-scope record is logged with the rule that admitted it. Write
    /// PERMISSION is unchanged (it was never checked here, and still is not), the `Edit`-time scope
    /// check and its byte-pinned refusal are unchanged, and a file never read is still refused.
    fn record_read(&self, ctx: &ToolContext, path: &std::path::Path) {
        self.log_admission(ctx, path);
        ledger::record(&self.ledger, path);
    }

    /// Record the WINDOW the read actually showed (#780 note 44197).
    ///
    /// A read that showed the whole file records the whole file; a read that showed
    /// `start..=start+num_lines-1` records that range, so a later `Edit` of a line the model never
    /// saw is still refused. "Whole" is a read that reached the end WITHOUT being asked to narrow
    /// (`windowed` is `offset`/`limit`) — so the default 2,000-line cap cutting a larger file is a
    /// range too, even when it was no window that was asked for.
    ///
    /// The recorded window is what was SELECTED, not what survived `spill::bound` afterwards: a
    /// result over 64 KiB is spilled to a preview plus a marker, and the model holds fewer lines
    /// than `num_lines`. Re-deriving the preview's boundary here would be a second, drifting
    /// definition of where the spill is; over-listing a window's tail is still a range, while
    /// under-listing a shown line is a refusal the model cannot diagnose from what it holds.
    fn record_shown(
        &self,
        ctx: &ToolContext,
        path: &std::path::Path,
        start: usize,
        num_lines: usize,
        total_lines: usize,
        windowed: bool,
    ) {
        self.log_admission(ctx, path);
        let end = start + num_lines.saturating_sub(1);
        // A zero-line selection (an `offset` past the end) names no line to range over, so it
        // stays the pre-existing whole-file answer.
        //
        // `total_lines` counts the phantom segment a trailing newline produces, and a whole
        // selection includes it: the numbered content ends `\n2001\t` with nothing after. So the
        // comparison is `end + 1` — a file whose only unselected "line" is that phantom one was
        // shown completely, and an edit of its last line spans it (`l2000\n` ends at the phantom).
        if num_lines == 0 || (!windowed && start == 1 && end + 1 >= total_lines) {
            ledger::record(&self.ledger, path);
        } else {
            ledger::record_lines(&self.ledger, path, start, end);
        }
    }

    /// Log the rule that admitted an out-of-scope read (#889), and nothing for an in-scope one.
    ///
    /// Recording is unconditional now, so this line is what keeps the widening from being silent:
    /// a report of an unexpected edit can name the rule that licensed it instead of "the ledger
    /// recorded it, somewhere". An in-scope read crossed nothing, so it needs no line.
    fn log_admission(&self, ctx: &ToolContext, path: &std::path::Path) {
        if self.scope.in_scope_explicitly(ctx, path) {
            return;
        }
        let why = if self.scope.in_scratch(ctx, path) {
            "the #604 session temp tree"
        } else if self.scope.in_created(path) {
            "written earlier by this session"
        } else {
            "the outside-read switch or an --add-dir root"
        };
        let line = format!(
            "read ledger: recorded out-of-scope read {} (admitted by {why}; an Edit of it is now \
             licensed)",
            path.display()
        );
        jack_provider::debug::log(&line);
    }
}

/// The outcome of a `Read` on an image path, bounded by `budget` (#546).
///
/// Under the budget this is the pre-existing behaviour: `read_image` base64-encodes the file into
/// the as-is `image` block the send site carries (#94). Over the budget the payload is **not
/// encoded at all** — the model gets a marker naming the path and a recall handle, and `data` is
/// `None` so no part of the payload can reach the wire.
///
/// The budget is a parameter rather than read from the environment so a test can drive both
/// branches without mutating process-wide state (tests run in parallel).
fn image_outcome(display: &str, path: &std::path::Path, budget: u64) -> Outcome {
    let decoded = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if jack_context::excess_over_budget(decoded, budget).is_some() {
        let media = jack_bridge::image_media_type(path).unwrap_or("image");
        // An image's payload is ALREADY the file the operator owns, so there is no copy to write:
        // the marker names that path plus a recall handle, and says plainly that re-reading it
        // meets this same budget instead of implying a way back (spec §3).
        let handle = jack_context::recall_handle(
            &path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "image".to_string()),
        );
        let location = format!(
            "The image file is at {} (recall handle {handle}) — it is the payload, so re-reading \
             it meets this same budget. To inspect it, shrink it first and Read the smaller file.",
            path.display()
        );
        return Outcome::Ok {
            content: jack_context::spill_marker(media, decoded, budget, &location),
            data: None,
        };
    }
    match jack_bridge::read_image(path) {
        Ok(block) => Outcome::Ok {
            content: format!("image file read: {display} ({decoded} bytes)"),
            data: Some(block),
        },
        Err(err) => Outcome::error(format!("Read: {err}")),
    }
}

#[async_trait]
impl Tool for Read {
    fn name(&self) -> &str {
        "Read"
    }

    fn description(&self) -> &str {
        &self.description
    }

    fn schema(&self) -> Value {
        let pages = format!(
            "Page range for PDF files (e.g., \"1-5\", \"3\", \"10-20\"). Only applicable to PDF files. Maximum {PDF_MAX_PAGES} pages per request."
        );
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["file_path"],
            "properties": {
                "file_path": { "type": "string", "description": "The absolute path to the file to read" },
                "limit": { "type": "integer", "exclusiveMinimum": 0, "maximum": 9007199254740991_u64,
                           "description": "The number of lines to read. Only provide if the file is too large to read at once." },
                "offset": { "type": "integer", "minimum": 0, "maximum": 9007199254740991_u64,
                            "description": "The line number to start reading from. Only provide if the file is too large to read at once" },
                "pages": { "type": "string",
                           "description": pages }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        let Some(file_path) = input.get("file_path").and_then(Value::as_str) else {
            return Outcome::error("Read: missing required `file_path`");
        };
        // §1: a relative path resolves against the call's cwd (the observed `Read ./f.txt`
        // succeeds and reports the absolute `filePath`); an absolute path is used as-is.
        // #673: a leading `~` is the running user's home, expanded first — `~` is not a path
        // prefix to the OS, so without this `~/.local/x` resolved as `<cwd>/~/.local/x`.
        let given = crate::home::expand_tilde(&PathBuf::from(file_path));
        let path = if given.is_absolute() {
            given
        } else {
            ctx.cwd.join(given)
        };
        let display = path.display().to_string();
        // The SCOPE gate (spec cli-surface §3, `--add-dir`): a read outside the workspace root
        // and outside every `--add-dir` root is refused HERE, in the tool — so a permission
        // bypass (`--no-guardrails`) cannot implicitly widen it. A path that does
        // not exist falls through to the documented "File does not exist" message below.
        //
        // #680: `self.scope` is the same rule plus two narrow widenings — a path this session's
        // own tools wrote (always), and any out-of-scope path when `JACK_OUTSIDE_READ` is on. The
        // message shape is unchanged, because it is the one the model and two suites pin.
        if path.exists() && !self.scope.admits(ctx, &path) {
            return Outcome::error(format!(
                "Read: {display} is outside the session's workspace. \
                 Restart with --add-dir on the directory to allow reading it."
            ));
        }
        // §1 (document bridge): a PDF is not dumped as raw bytes. The model sees the short
        // `"<fmt> file read: <path> (<N> bytes)"` result; the binary is retained in the transcript
        // `toolUseResult`. (PDF text **extraction** is not reproduced — spec §3 open question — so
        // the extracted-text sibling block is deferred, not faked.)
        if jack_bridge::is_document_path(&path) {
            return match std::fs::read(&path) {
                Ok(bytes) => {
                    self.record_read(ctx, &path);
                    Outcome::Ok {
                        content: jack_bridge::document_read_result("PDF", &display, bytes.len()),
                        data: Some(jack_bridge::pdf_tool_use_result(
                            &display,
                            &jack_bridge::base64_encode(&bytes),
                        )),
                    }
                }
                Err(err) => Outcome::error(format!("Read: {display}: {err}")),
            };
        }
        // §2 (bridge OFF default): an image is not read as text. Emit the **as-is base64 `image`
        // content block** the send site carries (#94) instead of failing on the binary — and fail
        // loudly if it can't be read, so a read that produced no image can never look like one.
        //
        // #546: an over-budget payload is **not** base64-encoded at all — the size is checked from
        // the file's metadata BEFORE `read_image` runs, so refusing costs nothing and no part of
        // the payload reaches the wire. The decision lives in `image_outcome` so a test can inject
        // a budget without touching process-wide env.
        if jack_bridge::is_image_path(&path) {
            let outcome = image_outcome(&display, &path, jack_context::payload_budget_from_env());
            // The ledger records a read only when an image block was ACTUALLY produced — the
            // pre-existing rule. A bounded payload produced a marker, not the content, so it does
            // not license a later `Edit` the way a real read does.
            if matches!(&outcome, Outcome::Ok { data: Some(_), .. }) {
                self.record_read(ctx, &path);
            }
            return outcome;
        }
        // #574: a file larger than the inline cap is never loaded whole. `read_to_string` put the
        // entire file in memory before any windowing, so reading one 2 GB build artefact was a
        // 2 GB process. The streamed path keeps only the requested window plus line COUNTS.
        let file_len = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        if file_len > crate::scan::READ_MAX_INLINE_BYTES && !notebook::is_notebook_path(&path) {
            // A binary this large is not text: report it as such instead of decoding garbage.
            if let Some(notice) = binary_notice(&path, &display) {
                self.record_read(ctx, &path);
                return Outcome::Ok {
                    content: notice,
                    data: Some(json!({
                        "type": "text",
                        "file": { "filePath": display, "content": "", "numLines": 0,
                                  "startLine": 1, "totalLines": 0 }
                    })),
                };
            }
            let (mut numbered, raw_slice, num_lines, start, total_lines, complete) =
                window_streamed(&path, &input);
            // `complete: false` means the scan stopped early, so `total_lines` is a LOWER BOUND
            // and "the window reached the end" cannot be concluded — a capped read is a range.
            self.record_shown(
                ctx,
                &path,
                start,
                num_lines,
                total_lines,
                input.get("offset").is_some() || input.get("limit").is_some() || !complete,
            );
            // The line total is a lower bound once the scan stops early, and a lower bound must
            // never print as an exact count — so the marker says which one it is.
            if !complete {
                numbered.push_str(&format!(
                    "\n\n[Read scan capped: this file is larger than {} MiB, so the line count \
                     stops at that scan. The total shown is a LOWER BOUND.]",
                    crate::scan::READ_SCAN_BYTES / (1024 * 1024)
                ));
            }
            return Outcome::Ok {
                content: crate::spill::bound("Read", &ctx.call_id, numbered),
                data: Some(json!({
                    "type": "text",
                    "file": {
                        "filePath": display,
                        "content": raw_slice,
                        "numLines": num_lines,
                        "startLine": start,
                        "totalLines": total_lines,
                    }
                })),
            };
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Outcome::error(format!(
                    "File does not exist. Note: your current working directory is {}.",
                    ctx.cwd.display()
                ));
            }
            Err(err) => return Outcome::error(format!("Read: {display}: {err}")),
        };

        // #590: a `.ipynb` is decoded into its cells before the text path sees it. The description
        // promises "all cells with their outputs, combining code, text, and visualizations"; the
        // raw JSON is nbformat scaffolding, base64 images and metadata instead. Both extensions
        // above (`is_document_path`, `is_image_path`) are decided by extension and `.ipynb` is
        // neither, so this branch is the only one it can reach. A file that does not PARSE as a
        // notebook falls through to the ordinary text read below — a malformed notebook is a
        // normal read, not a new error class — so the ledger `record` and the empty-file
        // `<system-reminder>` stay exactly where they were for every path.
        if notebook::is_notebook_path(&path) {
            if let Some(decoded) = notebook::parse(&raw) {
                let budget = jack_context::payload_budget_from_env();
                let rendered = notebook::render(&display, &decoded, budget);
                // The SAME window as a text file, over the RENDERED text: `offset`/`limit` count
                // lines the model can see, not cells. A 40-cell notebook is longer than 2 000 lines
                // only in pathological cases, but sharing the helper means it cannot silently
                // become a second, different rule if it ever is.
                //
                // The recorded range is therefore measured on the RENDER, while `Edit` matches its
                // `old_string` against the raw JSON and `licenses` counts lines THERE. For a whole
                // read the distinction never arises (the entry is `Whole`); for a windowed one it
                // is the least-bad reading, since the render is the only text the model was shown
                // and the raw JSON is not line-aligned with it. `NotebookEdit` gates on `has` alone
                // and so is unaffected either way.
                let (numbered, _, num_lines, start, total_lines) = window(&rendered, &input);
                self.record_shown(
                    ctx,
                    &path,
                    start,
                    num_lines,
                    total_lines,
                    input.get("offset").is_some() || input.get("limit").is_some(),
                );
                return Outcome::Ok {
                    content: crate::spill::bound("Read", &ctx.call_id, numbered),
                    data: Some(json!({
                        "type": "notebook",
                        "file": {
                            "filePath": display,
                            "nbformat": decoded.nbformat,
                            "numCells": decoded.cells.len(),
                            "numLines": num_lines,
                            "startLine": start,
                            "totalLines": total_lines,
                        }
                    })),
                };
            }
        }

        if raw.is_empty() {
            // Nothing to show is nothing to narrow: an empty file has no line a window could
            // exclude, so the read is a whole-file claim (a later `Write` to it stays licensed).
            self.record_read(ctx, &path);
            // §1.4: an empty (or offset-past-end) file yields a warning reminder as content.
            // Number every `\n`-split segment, including the trailing empty one (the observed
            // off-by-one: an empty file is one segment, so it reports 1 line).
            let total_lines = raw.split('\n').count();
            let content = format!(
                "<system-reminder>Warning: the file exists but is shorter than the provided \
                 offset (1). The file has {total_lines} lines.</system-reminder>"
            );
            return Outcome::Ok {
                content,
                data: Some(json!({
                    "type": "text",
                    "file": { "filePath": display, "content": "", "numLines": 1,
                              "startLine": 1, "totalLines": total_lines }
                })),
            };
        }

        let (numbered, raw_slice, num_lines, start, total_lines) = window(&raw, &input);
        // #780 note 44197: record the WINDOW, not the path. A successful read marks the file as
        // read for this session — but only the lines it showed are licensed for a later `Edit`,
        // so a 40-line window cannot license a rewrite 5 000 lines away.
        self.record_shown(
            ctx,
            &path,
            start,
            num_lines,
            total_lines,
            input.get("offset").is_some() || input.get("limit").is_some(),
        );

        Outcome::Ok {
            content: crate::spill::bound("Read", &ctx.call_id, numbered),
            data: Some(json!({
                "type": "text",
                "file": {
                    "filePath": display,
                    "content": raw_slice,
                    "numLines": num_lines,
                    "startLine": start,
                    "totalLines": total_lines,
                }
            })),
        }
    }
}

/// A notice when an over-cap file is binary, or `None` when it is text.
///
/// Only the leading block is read — the same probe `grep` and `git` use. Doing it here keeps the
/// streamed path from decoding gigabytes of build artefact as Latin-1 and handing the model
/// nonsense in place of a clear answer.
fn binary_notice(path: &Path, display: &str) -> Option<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path).ok()?;
    let mut probe = vec![0u8; crate::scan::BINARY_PROBE_BYTES];
    let read = file.read(&mut probe).ok()?;
    probe.truncate(read);
    crate::scan::is_binary_prefix(&probe).then(|| {
        format!(
            "binary file read: {display} ({} bytes; not decoded as text, so no window is shown)",
            std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
        )
    })
}

/// The `offset`/`limit` window over a file too large to load whole, read in one streaming pass.
///
/// Returns the same tuple as [`window`] plus whether the whole file was seen. Only the requested
/// window is retained; every other line is counted and dropped, so memory is bounded by the window
/// rather than by the file.
///
/// The SEGMENT model is [`window`]'s, because these two paths must be indistinguishable to a
/// caller: content is `split('\n')`, so N newlines yield N+1 segments and an empty file is one
/// segment. `read_until` yields only N records for such a file — the segment after the last newline
/// is empty and produces no record at all — so that final segment is emitted here. Skipping it
/// would leave every newline-terminated file one line short, which makes `shown_end < total_lines`
/// hold for a file that was read COMPLETELY and prints a false "truncated" marker.
fn window_streamed(path: &Path, input: &Value) -> (String, String, usize, usize, usize, bool) {
    use std::io::BufRead as _;

    // The window rule is [`window`]'s, deliberately including its two quirks: `limit: 0` selects
    // NOTHING (0 is not "unlimited" on this path), and `raw_slice` is the whole file only when
    // neither `offset` nor `limit` was given. Copying the expressions rather than tidying them is
    // what keeps a streamed read byte-identical to an inline one. Note `limit` is NOT reduced by
    // `first`: `window` does `skip(first).take(limit)`, so the window is `[first, first + limit)`.
    let first = input
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(1) as usize
        - 1;
    let limit = input
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| l as usize)
        .unwrap_or(DEFAULT_LIMIT);

    let mut selected: Vec<String> = Vec::new();
    let mut seen_bytes: u64 = 0;
    // The index of the segment currently being built (0-based).
    let mut line_index = 0usize;
    // The number of `\n` bytes seen; the TOTAL is this plus the trailing segment, below.
    let mut newlines = 0usize;
    let mut complete = true;

    // A segment belongs in the window when its index falls in `[first, first + limit)`.
    let in_window = |index: usize| index >= first && index < first.saturating_add(limit);

    let Ok(file) = std::fs::File::open(path) else {
        // NOT `complete: false`: that flag means "the scan hit the size cap", and the caller turns
        // it into a "larger than N MiB" marker. An unreadable file is a different failure and must
        // not be reported as a large one, so the message is the content and the scan is complete.
        return (
            format!("[Read failed: cannot open {} for reading.]", path.display()),
            String::new(),
            0,
            first + 1,
            1,
            true,
        );
    };
    let mut reader = std::io::BufReader::new(file);
    let mut line: Vec<u8> = Vec::new();
    // Set when the file's last record did not end in `\n`. That record IS the final segment, so it
    // is held here rather than emitted, and no empty segment follows it.
    let mut unterminated: Option<String> = None;
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) => break, // EOF — the trailing segment is handled after the loop
            Ok(n) => {
                seen_bytes = seen_bytes.saturating_add(n as u64);
                if seen_bytes > crate::scan::READ_SCAN_BYTES {
                    // Stop counting: past this the total is "at least", and the caller says so.
                    complete = false;
                    break;
                }
            }
            Err(_) => {
                complete = false;
                break;
            }
        }
        newlines += line.iter().filter(|b| **b == b'\n').count();
        // Strip exactly the trailing newline, which is what `split('\n')` removes and nothing
        // else. A `\r` is NOT stripped: `window` keeps it, so trimming it here would make a CRLF
        // file read differently on this path than on the inline one. A record holds at most one
        // `\n` — `read_until` stops at the first — so `trim_end_matches` removes that one.
        let text = String::from_utf8_lossy(&line)
            .trim_end_matches('\n')
            .to_string();
        if line.last() == Some(&b'\n') {
            if in_window(line_index) {
                selected.push(text);
            }
            line_index += 1;
        } else {
            // `read_until` only returns without a newline at EOF, so this is the last record and
            // there is nothing further to scan.
            unterminated = Some(text);
            break;
        }
    }
    if complete {
        // The trailing segment: the final unterminated line when there was one, otherwise the
        // empty segment after the last newline (and the empty file's single segment).
        let last = unterminated.unwrap_or_default();
        if in_window(line_index) {
            selected.push(last);
        }
    }
    let total_lines = newlines + 1;
    let start = first + 1;

    let num_lines = selected.len();
    let numbered = selected
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{}\t{line}", first + i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    let shown_end = first + num_lines;
    let numbered = if shown_end < total_lines {
        format!(
            "{numbered}\n\n[Read truncated: showing lines {start}-{shown_end} of \
             {total_lines}. Pass `offset`/`limit` to read another window.]"
        )
    } else {
        numbered
    };
    // `window` returns the file verbatim when neither `offset` nor `limit` was given, and its
    // segments re-joined by '\n' otherwise. Those differ only for a file whose final record has no
    // newline or whose line endings are not plain LF. Re-joining is what this path can do without
    // holding the whole file, and the `\n`-trimmed segments make it EXACT for LF files; a CRLF file
    // keeps its `\r` in every segment, so only the join differs, and `complete` still reports
    // whether the whole file was seen.
    let raw_slice = selected.join("\n");
    (numbered, raw_slice, num_lines, start, total_lines, complete)
}

/// The `offset`/`limit` window over `text`, numbered `cat -n` from `offset`.
///
/// Returns `(numbered, raw_slice, num_lines, start, total_lines)`. Factored out of the text path
/// (#590) so a decoded notebook is paged by exactly the same rules instead of growing a second,
/// subtly different window: a notebook `offset`/`limit` counts the lines of its RENDERED text, not
/// its cells.
///
/// `numbered` carries the `[Read truncated: …]` note when the window does not reach the end of the
/// text — #544's rule that a cut result must never read as a complete one. `raw_slice` is the
/// un-numbered selection, and is the whole of `text` when no window was asked for.
fn window(text: &str, input: &Value) -> (String, String, usize, usize, usize) {
    let segments: Vec<&str> = text.split('\n').collect();
    let total_lines = segments.len();
    let windowed = input.get("offset").is_some() || input.get("limit").is_some();
    let start = input
        .get("offset")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .max(1) as usize;
    let limit = input
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| l as usize)
        .unwrap_or(DEFAULT_LIMIT);
    let first = start.saturating_sub(1);
    let selected: Vec<&str> = segments.iter().skip(first).take(limit).copied().collect();
    let num_lines = selected.len();

    // §1.1: numbered content; §1.2: numbering starts at `offset`.
    let numbered = selected
        .iter()
        .enumerate()
        .map(|(i, line)| format!("{}\t{line}", first + i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    // #544: a cut result must never read as a complete one. When the window does not reach the
    // end of the file the model is told the range it received and the file's true length — the
    // default 2,000-line cap used to drop the rest with nothing in the text saying so. (The
    // structured `totalLines` cannot carry this: the text path discards `data`, so the mark has
    // to be in `content` itself.)
    let shown_end = first + num_lines;
    let numbered = if shown_end < total_lines {
        format!(
            "{numbered}\n\n[Read truncated: showing lines {start}-{shown_end} of \
             {total_lines}. Pass `offset`/`limit` to read another window.]"
        )
    } else {
        numbered
    };
    // `toolUseResult.file.content` is RAW: the whole file (no window) or the joined slice.
    let raw_slice = if windowed {
        selected.join("\n")
    } else {
        text.to_string()
    };

    (numbered, raw_slice, num_lines, start, total_lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::new_ledger;
    use crate::outside_read::{OutsideRead, Posture, SessionScope};
    use std::io::Write;
    use std::path::Path;

    fn ctx(cwd: &Path) -> ToolContext {
        ToolContext {
            workspace_root: cwd.to_path_buf(),
            cwd: cwd.to_path_buf(),
            call_id: "read-test".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn temp_file(name: &str, contents: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("jack-read-{}-{name}", std::process::id()));
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
        path
    }

    /// A unique directory, so two tests in one binary cannot collide.
    fn outside_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "jack-889-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx_with(root: &Path, scratch: Option<&Path>) -> ToolContext {
        ToolContext {
            workspace_root: root.to_path_buf(),
            cwd: root.to_path_buf(),
            call_id: "read-889".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: scratch.map(Path::to_path_buf),
            shim_path: None,
        }
    }

    /// A `Read` whose scope admits out-of-scope paths, as the `#680` switch does.
    fn open_read(ledger: ReadLedger) -> Read {
        Read::with_scope(
            ledger,
            &crate::description::DescriptionEnv::captured(),
            SessionScope::new(
                crate::ledger::new_created(),
                OutsideRead::new(true, Posture::Unprompted),
            ),
        )
    }

    /// #889: a read the gate ALLOWED is recorded, even though it is outside the workspace. Before
    /// this, the switch let the read through and then produced a file no `Edit` could ever touch —
    /// the ledger is a write's only licence, and `Edit` has no scope gate to fall back on.
    #[tokio::test]
    async fn an_allowed_out_of_scope_read_is_recorded() {
        let root = outside_dir("root");
        let outside = outside_dir("elsewhere");
        let path = outside.join("nginx.conf");
        std::fs::write(&path, "server {}\n").unwrap();

        let ledger = new_ledger();
        let out = open_read(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap() }),
                &ctx_with(&root, None),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(
            ledger::has(&ledger, &path),
            "an allowed out-of-scope read must be recorded"
        );
    }

    /// The whole point of recording it: the edit that follows the read is accepted. Before #889
    /// this refused with `NOT_READ` even though the file had just been read.
    #[tokio::test]
    async fn an_allowed_out_of_scope_read_licenses_an_edit() {
        let root = outside_dir("root2");
        let outside = outside_dir("elsewhere2");
        let path = outside.join("notes.md");
        std::fs::write(&path, "original\n").unwrap();

        let ledger = new_ledger();
        let out = open_read(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap() }),
                &ctx_with(&root, None),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");

        let out = crate::edit::Edit::new(ledger)
            .call(
                json!({
                    "file_path": path.to_str().unwrap(),
                    "old_string": "original",
                    "new_string": "changed",
                }),
                &ctx_with(&root, None),
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "edit must be licensed: {out:?}"
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "changed\n");
    }

    /// A read REFUSED by the gate still records nothing — the licence is the allowed read, not the
    /// attempt.
    #[tokio::test]
    async fn a_refused_out_of_scope_read_is_not_recorded() {
        let root = outside_dir("root3");
        let outside = outside_dir("elsewhere3");
        let path = outside.join("secret.conf");
        std::fs::write(&path, "x\n").unwrap();

        let ledger = new_ledger();
        // Closed gate: the same explicit scope only.
        let out = Read::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap() }),
                &ctx_with(&root, None),
            )
            .await;
        assert!(matches!(out, Outcome::Error { .. }), "{out:?}");
        assert!(
            !ledger::has(&ledger, &path),
            "a refused read records nothing"
        );
    }

    /// The in-scope case is untouched — the ordinary read still records, as it always did.
    #[tokio::test]
    async fn an_in_scope_read_is_still_recorded() {
        let root = outside_dir("root4");
        let path = root.join("inside.md");
        std::fs::write(&path, "inside\n").unwrap();

        let ledger = new_ledger();
        let out = Read::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap() }),
                &ctx_with(&root, None),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(ledger::has(&ledger, &path));
    }

    /// A file never read stays refused by `Edit` — the precondition this issue must not weaken.
    #[tokio::test]
    async fn a_never_read_file_stays_refused() {
        let root = outside_dir("root5");
        let path = root.join("unread.md");
        std::fs::write(&path, "unread\n").unwrap();

        let out = crate::edit::Edit::new(new_ledger())
            .call(
                json!({
                    "file_path": path.to_str().unwrap(),
                    "old_string": "unread",
                    "new_string": "changed",
                }),
                &ctx_with(&root, None),
            )
            .await;
        assert!(matches!(out, Outcome::Error { .. }), "{out:?}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "unread\n");
    }

    #[tokio::test]
    async fn success_numbers_lines_and_reports_raw_content() {
        let path = temp_file("numbered", "alpha\nbravo\ncharlie\ndelta\n");
        let cwd = std::env::temp_dir();
        let out = Read::new(new_ledger())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx(&cwd))
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(content, "1\talpha\n2\tbravo\n3\tcharlie\n4\tdelta\n5\t");
                let file = &data.unwrap()["file"];
                assert_eq!(file["content"], "alpha\nbravo\ncharlie\ndelta\n"); // raw, not numbered
                assert_eq!(file["numLines"], 5); // off-by-one reproduced
                assert_eq!(file["totalLines"], 5);
                assert_eq!(file["startLine"], 1);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn offset_and_limit_window() {
        let path = temp_file("window", "alpha\nbravo\ncharlie\ndelta\n");
        let cwd = std::env::temp_dir();
        let out = Read::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 2, "limit": 2 }),
                &ctx(&cwd),
            )
            .await;
        match out {
            Outcome::Ok { content, data } => {
                // #544: the window stops at line 3 of 5, so the result now SAYS it was cut. The
                // exact-equality assertion this replaces was the silent-cut-off defect itself.
                assert!(
                    content.starts_with("2\tbravo\n3\tcharlie"),
                    "the window is still numbered from the offset: {content}"
                );
                assert!(
                    content.contains("showing lines 2-3 of 5"),
                    "a partial read names the range and the true length: {content}"
                );
                let file = &data.unwrap()["file"];
                assert_eq!(file["content"], "bravo\ncharlie");
                assert_eq!(file["numLines"], 2);
                assert_eq!(file["startLine"], 2);
                assert_eq!(file["totalLines"], 5);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_file_is_the_documented_string() {
        let cwd = std::path::PathBuf::from("/tmp");
        let out = Read::new(new_ledger())
            .call(json!({ "file_path": "/no/such/jack-file" }), &ctx(&cwd))
            .await;
        match out {
            Outcome::Error { message } => {
                assert_eq!(
                    message,
                    "File does not exist. Note: your current working directory is /tmp."
                );
            }
            other => panic!("expected Error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn empty_file_is_a_warning_not_an_error() {
        let path = temp_file("empty", "");
        let cwd = std::env::temp_dir();
        let out = Read::new(new_ledger())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx(&cwd))
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(
                    content.contains("shorter than the provided offset"),
                    "{content}"
                );
                assert_eq!(data.unwrap()["file"]["totalLines"], 1);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn relative_path_resolves_against_the_cwd() {
        // §1: `Read ./f.txt` succeeds; the reported `filePath` is the resolved absolute path.
        let cwd = std::env::temp_dir();
        let name = format!("jack-read-rel-{}.txt", std::process::id());
        std::fs::write(cwd.join(&name), "hi\n").unwrap();
        let out = Read::new(new_ledger())
            .call(json!({ "file_path": name }), &ctx(&cwd))
            .await;
        match out {
            Outcome::Ok { data, .. } => {
                let reported = data.unwrap()["file"]["filePath"]
                    .as_str()
                    .unwrap()
                    .to_string();
                assert!(reported.ends_with(&name), "{reported}");
                assert!(std::path::Path::new(&reported).is_absolute(), "{reported}");
            }
            other => panic!("expected Ok for a relative path, got {other:?}"),
        }
        std::fs::remove_file(cwd.join(&name)).ok();
    }

    /// #780: a read inside the session's own scratch subtree is RECORDED even though the explicit
    /// scope does not admit it. The `/tmp` scratch remap (#604) puts files there that no `Edit`
    /// could otherwise ever touch, which is one of the reported routes into the refusal.
    #[tokio::test]
    async fn a_scratch_read_is_recorded_although_out_of_scope() {
        let workspace = std::env::temp_dir().join(format!("jack-780-ws-{}", std::process::id()));
        let scratch = std::env::temp_dir().join(format!("jack-780-scratch-{}", std::process::id()));
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        let file = scratch.join("note.md");
        std::fs::write(&file, "present\n").unwrap();

        // WITH the scratch seam: the read is licensed by the #604 exception, so it is recorded.
        let ledger = new_ledger();
        let mut with_scratch = ctx(&workspace);
        with_scratch.scratch_tmpdir = Some(scratch.clone());
        let out = Read::new(ledger.clone())
            .call(
                json!({ "file_path": file.to_str().unwrap() }),
                &with_scratch,
            )
            .await;
        assert!(
            matches!(out, Outcome::Ok { .. }),
            "the scratch read succeeds"
        );
        assert!(
            crate::ledger::has(&ledger, &file),
            "a scratch read must be recorded, or no Edit can reach the file"
        );

        // WITHOUT the scratch seam the same path is out of the workspace, so the gate refuses it
        // outright and nothing is recorded — the control that shows the scratch route is the
        // reason the arm above works at all.
        let plain = new_ledger();
        let out = Read::new(plain.clone())
            .call(
                json!({ "file_path": file.to_str().unwrap() }),
                &ctx(&workspace),
            )
            .await;
        assert!(
            matches!(out, Outcome::Error { .. }),
            "gate still refuses: {out:?}"
        );
        assert!(!crate::ledger::has(&plain, &file));

        let _ = std::fs::remove_dir_all(workspace);
        let _ = std::fs::remove_dir_all(scratch);
    }

    #[test]
    fn schema_requires_an_absolute_file_path() {
        let schema = Read::new(new_ledger()).schema();
        assert_eq!(schema["required"][0], "file_path");
        assert_eq!(schema["additionalProperties"], false);
    }

    #[test]
    fn description_is_the_verbatim_reference_bytes() {
        // Pinned from tools.json byte-for-byte; an edit or re-wrap moves the count.
        assert_eq!(Read::new(new_ledger()).description().len(), 1_666);
        assert!(Read::new(new_ledger())
            .description()
            .starts_with("Reads a file from the local filesystem."));
    }

    /// #544 Done-when 2/4: a truncated `Read` carries both the range it showed and the file's true
    /// length, so a partial read can never pass for the whole file. Before this, `limit` cut the
    /// output and said nothing — the `totalLines` that carried the truth lived in `data`, which the
    /// text path throws away (`crates/jack-cli/src/turn.rs`).
    #[tokio::test]
    async fn a_truncated_read_names_the_range_and_the_true_total() {
        let body: String = (1..=50).map(|i| format!("line{i}\n")).collect();
        let path = temp_file("trunc", &body);
        let cwd = std::env::temp_dir();
        let out = Read::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "limit": 10 }),
                &ctx(&cwd),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert!(
                    content.contains("10\tline10"),
                    "the window is shown: {content}"
                );
                assert!(
                    !content.contains("line11"),
                    "the rest is withheld: {content}"
                );
                assert!(
                    content.contains("showing lines 1-10 of 51"),
                    "the true length is named, not just the window: {content}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #780 note 44197: a read that showed the WHOLE file still records the whole file, so a later
    /// edit anywhere is licensed. The tightening must not have become "nothing is ever whole".
    #[tokio::test]
    async fn a_whole_read_licenses_any_line_of_the_file() {
        let body: String = (1..=50).map(|i| format!("line{i}\n")).collect();
        let path = temp_file("whole-ledger", &body);
        let cwd = std::env::temp_dir();
        let ledger = new_ledger();
        let out = Read::new(ledger.clone())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx(&cwd))
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(
            crate::ledger::licenses(&ledger, &path, &body, "line50\n"),
            "a whole read licenses its last line"
        );
    }

    /// #780 note 44197, the defect: an `offset`/`limit` read used to record the PATH, so a 10-line
    /// window licensed an edit 40 lines away in text the model had never seen. Only the window is
    /// recorded, and the license is exactly its lines.
    #[tokio::test]
    async fn a_windowed_read_licenses_only_its_own_lines() {
        let body: String = (1..=50).map(|i| format!("line{i}\n")).collect();
        let path = temp_file("windowed-ledger", &body);
        let cwd = std::env::temp_dir();
        let ledger = new_ledger();
        let out = Read::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 11, "limit": 10 }),
                &ctx(&cwd),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(
            crate::ledger::licenses(&ledger, &path, &body, "line11\n"),
            "the first shown line is licensed"
        );
        assert!(
            crate::ledger::licenses(&ledger, &path, &body, "line20\n"),
            "the last shown line is licensed"
        );
        assert!(
            !crate::ledger::licenses(&ledger, &path, &body, "line21\n"),
            "a line past the window is not"
        );
        assert!(
            !crate::ledger::licenses(&ledger, &path, &body, "line10\n"),
            "a line before the window is not"
        );
        assert!(
            crate::ledger::has(&ledger, &path),
            "the file is recorded, as a range"
        );
    }

    /// A windowed read whose window happens to reach the end is STILL a range: the lines before
    /// `offset` were never shown, so treating it as the whole file would re-open the defect for
    /// every tail read.
    #[tokio::test]
    async fn a_window_reaching_the_end_is_still_a_range() {
        let body: String = (1..=10).map(|i| format!("line{i}\n")).collect();
        let path = temp_file("tail-ledger", &body);
        let cwd = std::env::temp_dir();
        let ledger = new_ledger();
        let out = Read::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 5 }),
                &ctx(&cwd),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(
            crate::ledger::licenses(&ledger, &path, &body, "line10\n"),
            "a shown line past the offset is licensed"
        );
        assert!(
            !crate::ledger::licenses(&ledger, &path, &body, "line1\n"),
            "the head was not shown, so it is not licensed"
        );
    }

    /// The default 2,000-line cap cuts a large file the model never asked to window. The read is
    /// then a range of what it showed, not a license of the whole file — this is the same defect
    /// the `offset`/`limit` arm pins, reached by the cap instead of by a request.
    #[tokio::test]
    async fn a_read_cut_by_the_default_cap_is_a_range_not_the_whole_file() {
        let body: String = (1..=2_500).map(|i| format!("line{i}\n")).collect();
        let path = temp_file("capped-ledger", &body);
        let cwd = std::env::temp_dir();
        let ledger = new_ledger();
        let out = Read::new(ledger.clone())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx(&cwd))
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(
            crate::ledger::licenses(&ledger, &path, &body, "line2000\n"),
            "the last line the cap showed is licensed"
        );
        assert!(
            !crate::ledger::licenses(&ledger, &path, &body, "line2001\n"),
            "the first line the cap dropped is not"
        );
    }

    /// An `offset` past the end selects no line at all, so nothing can name a range and it stays
    /// the pre-existing whole-file claim (generous, and there is no shown line to be narrower).
    #[tokio::test]
    async fn an_offset_past_the_end_stays_a_whole_file_claim() {
        let path = temp_file("past-end-ledger", "alpha\nbravo\n");
        let cwd = std::env::temp_dir();
        let ledger = new_ledger();
        let out = Read::new(ledger.clone())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 99 }),
                &ctx(&cwd),
            )
            .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert!(
            crate::ledger::has(&ledger, &path),
            "a zero-line selection still records the path"
        );
    }

    /// #546 §4: an over-budget image is neither base64-encoded nor silently dropped — the model
    /// gets a marker naming the path and a recall handle, and `data` is `None`, which is what
    /// keeps the payload off the wire. Under the budget the block is built exactly as before.
    #[test]
    fn an_over_budget_image_is_marked_and_not_encoded() {
        // A real image path (extension decides the media type) whose bytes are over the budget
        // we pass in.
        let path = temp_file("budget.png", "not-really-a-png-but-bytes-are-what-matter");
        let decoded = std::fs::metadata(&path).unwrap().len();

        let over = image_outcome("budget.png", &path, decoded - 1);
        match over {
            Outcome::Ok { content, data } => {
                assert!(
                    data.is_none(),
                    "no image block may reach the wire: {data:?}"
                );
                assert!(
                    content.contains(jack_context::PAYLOAD_SPILL_TAG),
                    "the cut is visible: {content}"
                );
                assert!(
                    content.contains(&path.display().to_string()),
                    "the marker names where it came from: {content}"
                );
                assert!(
                    content.contains("jack-payload://"),
                    "the marker carries a recall handle: {content}"
                );
                assert!(
                    content.contains(&format!("{decoded} bytes decoded")),
                    "the marker names how big it was: {content}"
                );
                assert!(
                    content.contains("re-reading it meets this same budget"),
                    "an image's source file is provenance, not a way back: {content}"
                );
                assert!(
                    !content.contains("base64"),
                    "nothing was encoded, so nothing may be described as encoded: {content}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }

        // Just under the budget: the pre-existing behaviour is untouched.
        let under = image_outcome("budget.png", &path, decoded);
        match under {
            Outcome::Ok { content, data } => {
                assert!(
                    data.is_some(),
                    "a payload exactly at the budget fits, so the block is built"
                );
                assert!(
                    content.starts_with("image file read:"),
                    "the under-budget wording is unchanged: {content}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #590: the defect, end to end — a `.ipynb` read through the real `Read` tool returns cell
    /// source and output text, NOT the file's nbformat scaffolding and NOT the base64 payload.
    #[tokio::test]
    async fn a_notebook_is_read_as_cells_not_as_raw_json() {
        let notebook = r##"{
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": {"kernelspec": {"name": "python3"}},
            "cells": [
                {"cell_type": "markdown", "id": "a1b2c3", "source": ["# Title\n", "Text."]},
                {"cell_type": "code", "id": "d4e5f6", "source": "print(1)\n",
                 "outputs": [{"output_type": "stream", "name": "stdout", "text": "1\n"}]}
            ]
        }"##;
        let path = temp_file("nb.ipynb", notebook);
        let cwd = std::env::temp_dir();
        let out = Read::new(new_ledger())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx(&cwd))
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert!(
                    content.contains("# Title"),
                    "cell source is shown: {content}"
                );
                assert!(
                    content.contains("Text."),
                    "the second source line too: {content}"
                );
                assert!(
                    content.contains("stream (stdout)\n1"),
                    "outputs are shown: {content}"
                );
                assert!(
                    !content.contains("\"cell_type\"") && !content.contains("\"metadata\""),
                    "nbformat scaffolding must not reach the model: {content}"
                );
                let digest = data.unwrap();
                assert_eq!(digest["type"], "notebook");
                assert_eq!(digest["file"]["nbformat"], 4);
                assert_eq!(digest["file"]["numCells"], 2);
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #590: a `.ipynb` that is not a notebook is NOT a new error class — it is the pre-existing
    /// plain-text read, unchanged. This is the robustness requirement, asserted on the same tool.
    #[tokio::test]
    async fn a_malformed_notebook_falls_through_to_the_plain_text_read() {
        let path = temp_file("broken.ipynb", "not json at all\nsecond line\n");
        let cwd = std::env::temp_dir();
        let out = Read::new(new_ledger())
            .call(json!({ "file_path": path.to_str().unwrap() }), &ctx(&cwd))
            .await;
        match out {
            Outcome::Ok { content, data } => {
                assert_eq!(content, "1\tnot json at all\n2\tsecond line\n3\t");
                assert_eq!(data.unwrap()["type"], "text");
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    /// #590: the decoded text is paged by the SAME window as a text file — `offset`/`limit` count
    /// lines of the rendered notebook, and the `[Read truncated: …]` note is emitted by the shared
    /// helper rather than by a second, divergent rule.
    #[tokio::test]
    async fn a_notebook_window_counts_rendered_lines_and_states_the_cut() {
        let mut cells = Vec::new();
        for i in 0..40 {
            cells.push(format!(
                r##"{{"cell_type": "markdown", "source": "line {i}"}}"##
            ));
        }
        let text = format!(r##"{{"nbformat": 4, "cells": [{}]}}"##, cells.join(","));
        let path = temp_file("many.ipynb", &text);
        let cwd = std::env::temp_dir();
        let out = Read::new(new_ledger())
            .call(
                json!({ "file_path": path.to_str().unwrap(), "offset": 3, "limit": 4 }),
                &ctx(&cwd),
            )
            .await;
        match out {
            Outcome::Ok { content, .. } => {
                assert!(
                    content.starts_with("3\t"),
                    "numbering starts at offset: {content}"
                );
                assert!(
                    content.contains("[Read truncated: showing lines 3-6 of"),
                    "a cut window says so, and how long the whole is: {content}"
                );
            }
            other => panic!("expected Ok, got {other:?}"),
        }
    }

    #[test]
    fn description_is_rendered_from_the_session_environment() {
        // #304: the line cap and the image bullet come from what this session actually does.
        let session = crate::description::DescriptionEnv {
            vision: false,
            read_lines: 500,
            ..crate::description::DescriptionEnv::captured()
        };
        let rendered = Read::with_env(new_ledger(), &session);
        assert!(rendered.description().contains("up to 500 lines"));
        assert!(rendered
            .description()
            .contains("base64 `image` content block"));
        assert!(!rendered.description().contains("presented visually"));
        assert!(!rendered.description().contains("{{"));
        // The schema's PDF cap follows the same constant as the description.
        assert_eq!(
            rendered.schema()["properties"]["pages"]["description"],
            format!(
                "Page range for PDF files (e.g., \"1-5\", \"3\", \"10-20\"). Only applicable to PDF files. Maximum {} pages per request.",
                PDF_MAX_PAGES
            )
        );
    }

    /// #574: the streamed path and the in-memory path must be INDISTINGUISHABLE for the same
    /// bytes — same numbered text, same raw slice, same counts.
    ///
    /// This is the invariant the 16 MiB split depends on: a file one byte over the inline cap must
    /// read exactly like the same file one byte under it. Two traps it pins:
    ///
    /// - `window` counts `split('\n')` SEGMENTS, so N newlines are N+1 lines and an empty file is
    ///   one line. `read_until` yields only N records for a newline-terminated file, so the final
    ///   empty segment has to be emitted by hand; missing it makes every such file one short and
    ///   prints a false "truncated" marker on a complete read.
    /// - Only the trailing `\n` may be stripped. `window` keeps a `\r`, so trimming `\r` here made
    ///   a CRLF file read differently on this path than on the inline one.
    #[test]
    fn the_streamed_path_is_indistinguishable_from_the_in_memory_path() {
        let dir = std::env::temp_dir().join(format!("jack-read-parity-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let cases: &[(&str, &str)] = &[
            ("trailing_newline", "a\nb\n"),
            ("no_trailing_newline", "a\nb"),
            ("single_line", "only"),
            ("single_line_newline", "only\n"),
            ("blank_line_between", "a\n\nb\n"),
            ("empty", ""),
            ("just_newline", "\n"),
            ("two_newlines", "\n\n"),
            ("crlf", "a\r\nb\r\n"),
            ("crlf_no_trailing", "a\r\nb"),
        ];
        let inputs = [
            json!({}),
            json!({ "offset": 1 }),
            json!({ "offset": 2 }),
            json!({ "offset": 3 }),
            json!({ "offset": 2, "limit": 2 }),
            json!({ "limit": 3 }),
            json!({ "limit": 0 }),
            json!({ "offset": 99 }),
        ];
        for (name, text) in cases {
            let path = dir.join(name);
            std::fs::write(&path, text).unwrap();
            for input in &inputs {
                let (mem_numbered, mem_raw, mem_num, mem_start, mem_total) = window(text, input);
                let (str_numbered, str_raw, str_num, str_start, str_total, complete) =
                    window_streamed(&path, input);

                assert!(complete, "{name}: a tiny file is fully scanned");
                assert_eq!(
                    (str_total, str_num, str_start),
                    (mem_total, mem_num, mem_start),
                    "{name} / {input}: counts must match for {text:?}"
                );
                assert_eq!(str_raw, mem_raw, "{name} / {input}: raw slice for {text:?}");
                assert_eq!(
                    str_numbered, mem_numbered,
                    "{name} / {input}: numbered window for {text:?}"
                );
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
