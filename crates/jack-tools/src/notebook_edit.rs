//! The `NotebookEdit` tool (#591): replace, insert or delete one cell of a Jupyter notebook.
//!
//! ## Observed vs Jack's design
//!
//! The model-facing shape — name, the verbatim `description` (`descriptions/NotebookEdit.txt`) and
//! the `input_schema` — is the captured `tools` entry in
//! `conformance/fixtures/tools/tools.json` (authoritative). **No transcript of a notebook edit was
//! ever captured**, so every behavioural rule below is Jack's own design, pinned by
//! `docs/spec/tools/notebook-edit.md` and by the tests in this module. It reproduces no observed
//! bytes and claims none.
//!
//! ## Reuses the read side, never a second cell model
//!
//! `crate::notebook` (#590) is the only cell model. This tool calls [`notebook::parse`], mutates the
//! decoded [`Notebook`], and serialises back through each cell's [`Cell::raw`] — so every field the
//! tool does not name (`metadata`, `execution_count`, `outputs`, anything a future nbformat adds)
//! round-trips instead of being reconstructed from the typed fields that happened to survive.
//!
//! ## The two identity fields
//!
//! [`Cell`] keeps the nbformat 4.5+ `id` and the legacy (4.0–4.4 / nbgrader) `cell_id` **separate**
//! on purpose. The input is named `cell_id`, which would lie if it matched only the legacy field:
//! the rule (spec §3) is **4.5+ `id` first, legacy `cell_id` as fallback**, and the matched cell's
//! own field is the one preserved. See [`resolve`].

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use serde_json::{json, Value};

use crate::ledger::{self, CreatedPaths, ReadLedger};
use crate::notebook::{self, Cell, Notebook};
use crate::{Outcome, Tool, ToolContext};

/// The pinned description, verbatim from `conformance/fixtures/tools/tools.json`.
const DESCRIPTION: &str = include_str!("descriptions/NotebookEdit.txt");

/// The byte-pinned read-before-edit refusal, the same string `Edit`/`Write` return.
const NOT_READ: &str =
    "<tool_use_error>File has not been read yet. Read it first before writing to it.</tool_use_error>";

/// The three edit modes, exactly the schema's `enum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Replace,
    Insert,
    Delete,
}

impl Mode {
    /// Parse the input's `edit_mode`, defaulting to `replace` (the schema's stated default).
    fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("replace") => Ok(Self::Replace),
            Some("insert") => Ok(Self::Insert),
            Some("delete") => Ok(Self::Delete),
            Some(other) => Err(format!(
                "NotebookEdit: `edit_mode` must be one of replace|insert|delete, got {other:?}"
            )),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::Insert => "insert",
            Self::Delete => "delete",
        }
    }
}

/// The `NotebookEdit` tool.
pub struct NotebookEdit {
    ledger: ReadLedger,
    /// #680: the session's created-path set — a notebook this tool edits is one the session made.
    created: CreatedPaths,
}

impl NotebookEdit {
    /// A `NotebookEdit` sharing the session's [`ReadLedger`] with `Read`/`Edit`/`Write`.
    #[must_use]
    pub fn new(ledger: ReadLedger) -> Self {
        Self {
            ledger,
            created: crate::ledger::new_created(),
        }
    }

    /// Share the session's created-path set (#680).
    #[must_use]
    pub fn with_created(mut self, created: CreatedPaths) -> Self {
        self.created = created;
        self
    }
}

/// The identity fields a `Cell` carries, for the resolution rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Identity<'a> {
    /// The nbformat 4.5+ `id` — the primary match.
    Modern(&'a str),
    /// The legacy (4.0–4.4 / nbgrader) `cell_id` — the fallback.
    Legacy(&'a str),
}

/// Resolve `wanted` to a cell index under the pinned rule (spec §3).
///
/// **4.5+ `id` first, legacy `cell_id` second.** The field's own name says `cell_id`, so a rule that
/// only consulted the legacy field would make the tool useless on every current notebook *and* the
/// name would lie about which identity it matched — the "a field named after a behaviour is not the
/// behaviour" failure this pin exists to prevent.
fn resolve<'a>(cells: &[Cell], wanted: &'a str) -> Option<(usize, Identity<'a>)> {
    if let Some(i) = cells.iter().position(|c| c.id.as_deref() == Some(wanted)) {
        return Some((i, Identity::Modern(wanted)));
    }
    cells
        .iter()
        .position(|c| c.cell_id.as_deref() == Some(wanted))
        .map(|i| (i, Identity::Legacy(wanted)))
}

/// The `source` field in nbformat's canonical list-of-lines form.
///
/// `notebook::source_text` joins a list without inserting anything, so splitting on the newline and
/// keeping it on each part round-trips the text exactly through the read side.
fn source_lines(text: &str) -> Value {
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    for (i, ch) in text.char_indices() {
        if ch == '\n' {
            parts.push(text[start..=i].to_string());
            start = i + 1;
        }
    }
    if start < text.len() {
        parts.push(text[start..].to_string());
    }
    Value::Array(parts.into_iter().map(Value::String).collect())
}

/// The `cell_type` to write: the supplied one, else the current cell's (spec §5).
fn cell_type_for(supplied: Option<&str>, current: Option<&str>) -> Result<String, String> {
    match supplied {
        Some(t @ ("code" | "markdown")) => Ok(t.to_string()),
        Some(other) => Err(format!(
            "NotebookEdit: `cell_type` must be one of code|markdown, got {other:?}"
        )),
        None => match current {
            Some(t) => Ok(t.to_string()),
            None => Err(
                "NotebookEdit: `cell_type` is required for edit_mode=insert (there is no current \
                 cell to default from)"
                    .to_string(),
            ),
        },
    }
}

/// A fresh nbformat 4.5+ cell id.
///
/// A notebook whose cells carry `id` must not gain an id-less cell — that would make the file
/// invalid against its own `nbformat_minor`. 8 lowercase hex characters is the shape nbformat
/// requires (1–64 of `[a-z0-9_-]`); it need only be unique within the notebook, and a
/// collision is re-drawn.
fn fresh_cell_id(notebook: &Notebook) -> String {
    loop {
        let id = format!("{:08x}", u64::from(std::process::id()) ^ fast_entropy());
        if !notebook.cells.iter().any(|c| c.id.as_deref() == Some(&id)) {
            return id;
        }
    }
}

/// Cheap entropy for an id, without a dependency: the clock's nanosecond remainder mixed with a
/// counter. Uniqueness inside one notebook is all that is required, and [`fresh_cell_id`] re-draws.
fn fast_entropy() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    nanos ^ (n.wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

/// The notebook's JSON with cells replaced and the top-level fields preserved.
fn serialise(root: &Value, cells: &[Cell]) -> String {
    let mut out = root.clone();
    let raws: Vec<Value> = cells.iter().map(|c| c.raw.clone()).collect();
    if let Some(obj) = out.as_object_mut() {
        obj.insert("cells".to_string(), Value::Array(raws));
    }
    // Jupyter writes pretty-printed JSON with a trailing newline; matching it keeps a round-trip of
    // an unmodified notebook stable.
    let mut text = serde_json::to_string_pretty(&out).unwrap_or_else(|_| out.to_string());
    text.push('\n');
    text
}

/// The raw JSON of one cell after the edit, ready to go back into the notebook.
fn raw_with_source(cell: &Cell, cell_type: &str, source: &str, mode: Mode) -> Value {
    let mut raw = cell.raw.clone();
    if let Some(obj) = raw.as_object_mut() {
        obj.insert(
            "cell_type".to_string(),
            Value::String(cell_type.to_string()),
        );
        obj.insert("source".to_string(), source_lines(source));
        // Outputs belong to the source that produced them. Replacing a code cell's source while
        // keeping its old outputs is a notebook that lies about what ran (spec §4).
        if mode == Mode::Replace && cell_type == "code" {
            obj.insert("outputs".to_string(), Value::Array(Vec::new()));
            obj.remove("execution_count");
            obj.insert("execution_count".to_string(), Value::Null);
        }
    }
    raw
}

/// The raw JSON of a newly inserted cell.
///
/// `id` is `Some` only when the notebook already uses 4.5+ ids: adding an id to a 4.2 notebook
/// would make the file inconsistent with its own `nbformat_minor`, and adding an id-LESS cell to a
/// 4.5 one would do the same in the other direction.
fn new_raw(cell_type: &str, source: &str, id: Option<String>) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "cell_type".to_string(),
        Value::String(cell_type.to_string()),
    );
    if let Some(id) = id {
        obj.insert("id".to_string(), Value::String(id));
    }
    obj.insert(
        "metadata".to_string(),
        Value::Object(serde_json::Map::new()),
    );
    obj.insert("source".to_string(), source_lines(source));
    if cell_type == "code" {
        obj.insert("execution_count".to_string(), Value::Null);
        obj.insert("outputs".to_string(), Value::Array(Vec::new()));
    }
    Value::Object(obj)
}

/// Whether `input` carries any property the pinned schema does not declare.
///
/// `additionalProperties: false` is part of the captured schema, so this is not a nicety: it is what
/// makes `cell_number` — described by the fixture's prose but absent from its schema — **not an
/// input** (spec §2.1).
fn unknown_property(input: &Value) -> Option<String> {
    const DECLARED: [&str; 5] = [
        "notebook_path",
        "new_source",
        "cell_id",
        "cell_type",
        "edit_mode",
    ];
    let obj = input.as_object()?;
    obj.keys()
        .find(|k| !DECLARED.contains(&k.as_str()))
        .cloned()
}

/// The path must lie inside the same scope `Read`/`Edit`/`Write` use.
///
/// This delegates to [`ToolContext::permits_read`] rather than re-deriving the rule: the scope gate
/// is one predicate (workspace root + `--add-dir` roots, canonicalised), and a second copy of it
/// here is exactly how two tools come to disagree about what "in the workspace" means.
fn within_scope(path: &Path, ctx: &ToolContext) -> bool {
    ctx.permits_read(path)
}

#[async_trait]
impl Tool for NotebookEdit {
    fn name(&self) -> &str {
        "NotebookEdit"
    }

    fn description(&self) -> &str {
        DESCRIPTION
    }

    fn schema(&self) -> Value {
        json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "additionalProperties": false,
            "required": ["notebook_path", "new_source"],
            "properties": {
                "cell_id": {
                    "description": "The ID of the cell to edit. When inserting a new cell, the new cell will be inserted after the cell with this ID, or at the beginning if not specified.",
                    "type": "string"
                },
                "cell_type": {
                    "description": "The type of the cell (code or markdown). If not specified, it defaults to the current cell type. If using edit_mode=insert, this is required.",
                    "type": "string",
                    "enum": ["code", "markdown"]
                },
                "edit_mode": {
                    "description": "The type of edit to make (replace, insert, delete). Defaults to replace.",
                    "type": "string",
                    "enum": ["replace", "insert", "delete"]
                },
                "new_source": {
                    "description": "The new source for the cell",
                    "type": "string"
                },
                "notebook_path": {
                    "description": "The absolute path to the Jupyter notebook file to edit (must be absolute, not relative)",
                    "type": "string"
                }
            }
        })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Outcome {
        // `additionalProperties: false` — the captured schema's own rule, and the one that settles
        // `cell_number` (spec §2.1).
        if let Some(extra) = unknown_property(&input) {
            return Outcome::error(format!(
                "NotebookEdit: `{extra}` is not a declared input; the tool accepts notebook_path, \
                 new_source, cell_id, cell_type, edit_mode. (`cell_number` is described by the \
                 captured description but is NOT in the captured input_schema, so it is not an \
                 input — position with `cell_id`.)"
            ));
        }

        let Some(notebook_path) = input.get("notebook_path").and_then(Value::as_str) else {
            return Outcome::error("NotebookEdit: missing required `notebook_path`");
        };
        // Required unconditionally, including for `delete` where it is never written (spec §2.2).
        let Some(new_source) = input.get("new_source").and_then(Value::as_str) else {
            return Outcome::error(
                "NotebookEdit: missing required `new_source` (the captured schema requires it even \
                 for edit_mode=delete, where it is not used)",
            );
        };
        let mode = match Mode::parse(input.get("edit_mode").and_then(Value::as_str)) {
            Ok(m) => m,
            Err(message) => return Outcome::error(message),
        };
        let cell_id = input.get("cell_id").and_then(Value::as_str);
        let supplied_type = input.get("cell_type").and_then(Value::as_str);

        // #856: resolved the way `Write`/`Edit` resolve — `~` is the running user's home and a
        // RELATIVE path is against the call's `cwd`, so the policy check below judges the file the
        // tool actually opens rather than one spelled against the process cwd. The extension test
        // stays on the given spelling: resolution cannot change a leaf's extension.
        let given = crate::home::expand_tilde(&PathBuf::from(notebook_path));
        let path = if given.is_absolute() {
            given
        } else {
            ctx.cwd.join(given)
        };
        // #856: Jack's own policy paths — checked BEFORE the extension gate, and before the scope
        // and read-first gates. Before the extension gate on purpose: a policy layer is a `.json`,
        // so a model told to change its own settings may well reach for this tool, and the
        // extension error is an ordinary `harness_error` the loop can convert into a wait-watcher.
        // The ownership message is `guard_denied` and says "edit it yourself", so it stops the
        // conversion (#813). The extension test below now only answers for NON-policy paths.
        if let Some(refusal) = crate::policy_paths::refusal_for(&path, &ctx.cwd) {
            return Outcome::guard_denied(refusal);
        }
        if !notebook::is_notebook_path(&path) {
            return Outcome::error(format!(
                "NotebookEdit: {notebook_path} is not a Jupyter notebook (.ipynb)"
            ));
        }
        if !within_scope(&path, ctx) {
            return Outcome::Denied {
                reason: format!(
                    "NotebookEdit: {notebook_path} is outside the workspace roots this session may \
                     edit"
                ),
                // #800 (Finding 1): refused by the TOOL's own scope test, which no permission
                // mode can grant — the same class as an engine refusal, and the same class
                // `edit`/`Write` reach through the engine's write-scope gate. The notebook
                // provably was not written, so a conversion must not re-run it.
                guard_refused: true,
            };
        }
        // The same read-before-edit gate `Edit`/`Write` apply (§7 of the spec).
        if !ledger::has(&self.ledger, &path) {
            crate::edit::refuse_not_read(&self.ledger, &path);
            return Outcome::harness_error(NOT_READ);
        }
        // #887: the notebook changed on disk since the read. A cell edit is located by
        // `cell_id`, so a concurrent change can move content under the cell being written just as
        // an append does for `Edit`.
        if !ledger::unchanged(&self.ledger, &path) {
            crate::edit::refuse_stale(&path);
            return Outcome::harness_error(crate::edit::STALE);
        }

        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) => return Outcome::error(format!("NotebookEdit: {notebook_path}: {err}")),
        };
        let root: Value = match serde_json::from_str(&text) {
            Ok(root) => root,
            Err(err) => {
                return Outcome::error(format!(
                    "NotebookEdit: {notebook_path} is not a notebook: {err}"
                ))
            }
        };
        let Some(mut notebook) = notebook::parse(&text) else {
            // `Read` degrades to plain text here; an EDIT has no correct text interpretation of a
            // malformed notebook, so it is an error rather than a fall-through (spec §7).
            return Outcome::error(format!(
                "NotebookEdit: {notebook_path} does not parse as a Jupyter notebook (nbformat / \
                 cells are missing or the wrong shape)"
            ));
        };

        // The notebook already carries 4.5+ ids (or does not); a NEW cell must follow suit so the
        // file stays valid against its own nbformat_minor.
        let ids_in_use = notebook.cells.iter().any(|c| c.id.is_some());

        let summary = match mode {
            Mode::Insert => {
                // `insert` requires `cell_type`: there is no current cell to default from.
                let cell_type = match cell_type_for(supplied_type, None) {
                    Ok(t) => t,
                    Err(message) => return Outcome::error(message),
                };
                let position = match cell_id {
                    Some(wanted) => match resolve(&notebook.cells, wanted) {
                        Some((i, _)) => i + 1,
                        None => return Outcome::error(not_found(wanted, notebook_path)),
                    },
                    None => 0,
                };
                // Follow the notebook's own id convention: a 4.5+ notebook must not gain an
                // id-less cell, and a 4.2 one must not gain an id it cannot represent.
                let id = ids_in_use.then(|| fresh_cell_id(&notebook));
                let raw = new_raw(&cell_type, new_source, id);
                let cell = cell_from_raw(&raw);
                notebook.cells.insert(position, cell);
                format!(
                    "Inserted a new {cell_type} cell at index {position} of {notebook_path} \
                     (edit_mode=insert)."
                )
            }
            Mode::Replace => {
                let Some(wanted) = cell_id else {
                    return Outcome::error(
                        "NotebookEdit: `cell_id` is required for edit_mode=replace",
                    );
                };
                let Some((index, _identity)) = resolve(&notebook.cells, wanted) else {
                    return Outcome::error(not_found(wanted, notebook_path));
                };
                let current = notebook.cells[index].cell_type.clone();
                let cell_type = match cell_type_for(supplied_type, Some(&current)) {
                    Ok(t) => t,
                    Err(message) => return Outcome::error(message),
                };
                let raw = raw_with_source(
                    &notebook.cells[index],
                    &cell_type,
                    new_source,
                    Mode::Replace,
                );
                notebook.cells[index] = cell_from_raw(&raw);
                format!(
                    "Replaced the source of cell `{wanted}` (now a {cell_type} cell) in \
                     {notebook_path} (edit_mode=replace)."
                )
            }
            Mode::Delete => {
                let Some(wanted) = cell_id else {
                    return Outcome::error(
                        "NotebookEdit: `cell_id` is required for edit_mode=delete",
                    );
                };
                let Some((index, _identity)) = resolve(&notebook.cells, wanted) else {
                    return Outcome::error(not_found(wanted, notebook_path));
                };
                // `new_source` is required by the schema but meaningless here: it is discarded
                // rather than written (spec §2.2).
                notebook.cells.remove(index);
                format!(
                    "Deleted cell `{wanted}` from {notebook_path} (edit_mode=delete; the required \
                     `new_source` is not used by a delete)."
                )
            }
        };

        let text = serialise(&root, &notebook.cells);
        if let Err(err) = std::fs::write(&path, text) {
            return Outcome::error(format!("NotebookEdit: {notebook_path}: {err}"));
        }
        ledger::record(&self.ledger, &path);
        // #680: the session made this notebook, so reading it back is not a boundary crossing.
        crate::ledger::record_created(&self.created, std::slice::from_ref(&path));

        Outcome::ok_with_data(
            summary,
            json!({
                "path": notebook_path,
                "edit_mode": mode.as_str(),
                "cell_id": cell_id,
                "cells": notebook.cells.len(),
            }),
        )
    }
}

/// A [`Cell`] from JSON, through the notebook module's own decoder.
///
/// `Cell::from_value` is private to `notebook.rs`, and inventing a second cell constructor here is
/// exactly the duplication #590's seam exists to avoid. The public path is the module's `parse`,
/// so this wraps the raw cell in a minimal one-cell notebook and decodes it — the SAME decoder a
/// file goes through.
fn cell_from_raw(raw: &Value) -> Cell {
    let wrapper = json!({ "nbformat": 4, "cells": [raw.clone()] });
    notebook::parse(&wrapper.to_string())
        .and_then(|n| n.cells.into_iter().next())
        .unwrap_or_else(|| {
            // Unreachable: the wrapper is a valid notebook by construction. A panic here would be
            // worse than a cell carrying the raw it was built from, so fall back to the read side's
            // own shape.
            Cell {
                cell_type: raw
                    .get("cell_type")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                id: raw.get("id").and_then(Value::as_str).map(str::to_string),
                cell_id: raw
                    .get("cell_id")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                source: raw.get("source").cloned().unwrap_or(Value::Null),
                outputs: Vec::new(),
                raw: raw.clone(),
            }
        })
}

/// The unmatched-id error, naming the ID and the file (spec §8).
fn not_found(wanted: &str, path: &str) -> String {
    format!("NotebookEdit: no cell with id `{wanted}` in {path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> ToolContext {
        ToolContext {
            workspace_root: std::env::temp_dir(),
            cwd: std::env::temp_dir(),
            call_id: "nb1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        }
    }

    fn nb(name: &str, body: &str) -> crate::scratch::ScratchFile {
        let path = crate::scratch::ScratchFile::new(&format!("jack-nbedit-{name}"));
        std::fs::write(&path, body).expect("write fixture");
        path
    }

    fn tool_with(path: &Path) -> NotebookEdit {
        let t = NotebookEdit::new(ledger::new_ledger());
        ledger::record(&t.ledger, path);
        t
    }

    /// #856: a notebook inside a policy DIRECTORY is refused. The `.ipynb` leaf keeps the extension
    /// gate satisfied even though the policy check now runs ahead of it, so this covers the
    /// directory arm without relying on that ordering.
    #[tokio::test]
    async fn a_notebook_inside_the_plugin_directory_is_refused() {
        let dir = std::env::temp_dir()
            .join(".jack")
            .join("plugin")
            .join("jack-dev");
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("demo.ipynb");
        std::fs::write(&target, body()).unwrap();
        let out = tool_with(&target)
            .call(
                json!({ "notebook_path": target.to_str().unwrap(), "new_source": "x",
                        "cell_id": "aaa111" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("plugin directory"), "{reason}");
        assert!(reason.contains("operator"), "{reason}");
        // Refused, not applied: the fixture is the bytes it was written with.
        assert_eq!(std::fs::read_to_string(&target).unwrap(), body());
    }

    /// #856: a POLICY FILE is a `.json`, not an `.ipynb`, so this tool used to answer with the
    /// extension error — a plain `harness_error` the loop can wait-watch — and never reached the
    /// guard. The policy check now runs first, so the ownership answer is the one that shows.
    ///
    /// `settings.local.json` is named explicitly: it is the fourth `SettingsLayers` field and the
    /// per-project operator override, which no arm covered before this test.
    #[tokio::test]
    async fn the_local_settings_file_is_refused_before_the_extension_gate() {
        let project = std::env::temp_dir().join(".jack");
        std::fs::create_dir_all(&project).unwrap();
        let target = project.join("settings.local.json");
        let out = tool_with(&target)
            .call(
                json!({ "notebook_path": target.to_str().unwrap(), "new_source": "x",
                        "cell_id": "aaa111" }),
                &ctx(),
            )
            .await;
        assert!(
            out.is_guard_refused(),
            "expected a guard denial, got {out:?}"
        );
        let Outcome::Denied { reason, .. } = &out else {
            unreachable!()
        };
        assert!(reason.contains("settings.local.json"), "{reason}");
        assert!(reason.contains("project local settings file"), "{reason}");
        // The extension error must NOT be what answered, or the ownership reason is lost.
        assert!(!reason.contains("not a Jupyter notebook"), "{reason}");
        assert!(reason.contains("operator"), "{reason}");
    }

    fn body() -> String {
        json!({
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": { "kernelspec": { "name": "python3" } },
            "cells": [
                { "cell_type": "markdown", "id": "aaa111", "metadata": {},
                  "source": ["# Title\n"] },
                { "cell_type": "code", "id": "bbb222", "metadata": {}, "execution_count": 3,
                  "outputs": [{ "output_type": "stream", "name": "stdout", "text": "hi\n" }],
                  "source": ["print('hi')\n"] }
            ]
        })
        .to_string()
    }

    fn read(path: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).expect("read back"))
            .expect("valid json")
    }

    fn text_of(cell: &Value) -> String {
        notebook::source_text(cell.get("source").unwrap_or(&Value::Null))
    }

    async fn run(path: &Path, input: Value) -> Outcome {
        tool_with(path).call(input, &ctx()).await
    }

    #[test]
    fn the_description_is_the_captured_bytes() {
        // #897: read at RUNTIME, not `include_str!`, and skipped when absent — the publish export
        // prunes `conformance/`, so an embed made the exported test binary unbuildable and a bare
        // `expect` redded it instead (#304 is the same rule for the same reason).
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../conformance/fixtures/tools/tools.json"
        );
        let Ok(raw) = std::fs::read_to_string(path) else {
            eprintln!(
                "SKIP (#897): {path} is absent (a publish-export tree prunes conformance/), so the \
                 NotebookEdit capture comparison cannot run; it did NOT pass vacuously"
            );
            return;
        };
        let fixture: Value = serde_json::from_str(&raw).expect("capture parses");
        let entry = fixture
            .as_array()
            .expect("array")
            .iter()
            .find(|e| e["name"] == "NotebookEdit")
            .expect("the capture has NotebookEdit");
        assert_eq!(DESCRIPTION, entry["description"].as_str().unwrap());
        // The schema Jack advertises must be the captured one, key for key.
        assert_eq!(
            NotebookEdit::new(ledger::new_ledger()).schema(),
            entry["input_schema"]
        );
    }

    #[test]
    fn the_schema_declares_no_cell_number_and_requires_new_source() {
        let s = NotebookEdit::new(ledger::new_ledger()).schema();
        assert!(
            s["properties"].get("cell_number").is_none(),
            "cell_number is described by the capture but NOT declared: {s}"
        );
        assert_eq!(s["additionalProperties"], false);
        let required: Vec<&str> = s["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        assert_eq!(required, vec!["notebook_path", "new_source"]);
    }

    #[test]
    fn cell_id_matches_the_modern_id_before_the_legacy_one() {
        let cells = vec![
            Cell {
                cell_type: "code".into(),
                id: None,
                cell_id: Some("dup".into()),
                source: Value::Null,
                outputs: vec![],
                raw: json!({}),
            },
            Cell {
                cell_type: "code".into(),
                id: Some("dup".into()),
                cell_id: None,
                source: Value::Null,
                outputs: vec![],
                raw: json!({}),
            },
        ];
        // The 4.5+ `id` wins even though the legacy field matches an EARLIER cell.
        assert_eq!(resolve(&cells, "dup"), Some((1, Identity::Modern("dup"))));

        let legacy_only = vec![Cell {
            cell_type: "code".into(),
            id: None,
            cell_id: Some("old7".into()),
            source: Value::Null,
            outputs: vec![],
            raw: json!({}),
        }];
        assert_eq!(
            resolve(&legacy_only, "old7"),
            Some((0, Identity::Legacy("old7")))
        );
        assert_eq!(resolve(&legacy_only, "nope"), None);
    }

    #[test]
    fn source_lines_round_trips_through_the_read_side() {
        for text in ["", "one line", "a\nb\n", "a\nb", "\n\n"] {
            assert_eq!(
                notebook::source_text(&source_lines(text)),
                text,
                "{text:?} must round-trip"
            );
        }
    }

    #[tokio::test]
    async fn cell_number_is_refused_because_the_schema_does_not_declare_it() {
        let file = nb("cellnum.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "new_source": "x",
                    "cell_number": 1 }),
        )
        .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("cell_number"), "{message}");
                assert!(message.contains("not an input"), "{message}");
            }
            other => panic!("expected an error, got {other:?}"),
        }
        // The file is untouched.
        assert_eq!(read(&file)["cells"][0]["id"], "aaa111");
    }

    #[tokio::test]
    async fn replace_rewrites_the_source_and_clears_code_outputs() {
        let file = nb("replace.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "bbb222",
                    "new_source": "print('new')\n" }),
        )
        .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let doc = read(&file);
        assert_eq!(text_of(&doc["cells"][1]), "print('new')\n");
        assert_eq!(
            doc["cells"][1]["outputs"],
            json!([]),
            "stale outputs from the old source must not survive"
        );
        assert_eq!(doc["cells"][1]["execution_count"], Value::Null);
        // The sibling cell and the notebook's own metadata are untouched.
        assert_eq!(doc["cells"][0]["id"], "aaa111");
        assert_eq!(doc["metadata"]["kernelspec"]["name"], "python3");
    }

    #[tokio::test]
    async fn replace_defaults_cell_type_to_the_current_one() {
        let file = nb("defaulttype.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "new_source": "## Sub\n" }),
        )
        .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        assert_eq!(read(&file)["cells"][0]["cell_type"], "markdown");
    }

    #[tokio::test]
    async fn a_legacy_cell_id_still_selects_the_cell() {
        let legacy = json!({
            "nbformat": 4, "nbformat_minor": 2, "metadata": {},
            "cells": [
                { "cell_type": "code", "cell_id": "legacy-7", "metadata": {}, "source": "x = 1" },
                { "cell_type": "code", "cell_id": "legacy-8", "metadata": {}, "source": "y = 2" }
            ]
        })
        .to_string();
        let file = nb("legacy.ipynb", &legacy);
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "legacy-8",
                    "new_source": "y = 3" }),
        )
        .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let doc = read(&file);
        assert_eq!(text_of(&doc["cells"][1]), "y = 3");
        // The legacy identity is PRESERVED — never rewritten into a 4.5+ `id`.
        assert_eq!(doc["cells"][1]["cell_id"], "legacy-8");
        assert!(doc["cells"][1].get("id").is_none(), "{doc}");
    }

    #[tokio::test]
    async fn insert_places_after_the_named_cell_and_at_the_front_without_one() {
        let file = nb("insert.ipynb", &body());
        let after = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "edit_mode": "insert", "cell_type": "code", "new_source": "z = 0\n" }),
        )
        .await;
        assert!(matches!(after, Outcome::Ok { .. }), "{after:?}");
        let doc = read(&file);
        assert_eq!(doc["cells"].as_array().unwrap().len(), 3);
        assert_eq!(text_of(&doc["cells"][1]), "z = 0\n", "placed AFTER aaa111");
        // A notebook that carries ids must not gain an id-less cell.
        assert!(
            doc["cells"][1]["id"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "the inserted cell carries a fresh id: {doc}"
        );

        let front = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "edit_mode": "insert",
                    "cell_type": "markdown", "new_source": "# Front\n" }),
        )
        .await;
        assert!(matches!(front, Outcome::Ok { .. }), "{front:?}");
        let doc = read(&file);
        assert_eq!(text_of(&doc["cells"][0]), "# Front\n", "no cell_id = front");
    }

    #[tokio::test]
    async fn insert_without_cell_type_is_refused() {
        let file = nb("inserttype.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "edit_mode": "insert",
                    "cell_id": "aaa111", "new_source": "x" }),
        )
        .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("cell_type"), "{message}");
                assert!(message.contains("required"), "{message}");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn delete_removes_the_cell_and_discards_the_required_new_source() {
        let file = nb("delete.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "edit_mode": "delete", "new_source": "ignored-but-required" }),
        )
        .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let doc = read(&file);
        assert_eq!(doc["cells"].as_array().unwrap().len(), 1);
        assert_eq!(doc["cells"][0]["id"], "bbb222");
        // The forced `new_source` was NOT written anywhere.
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.contains("ignored-but-required"), "{text}");
    }

    #[tokio::test]
    async fn a_delete_without_new_source_is_refused_by_the_captured_required_list() {
        let file = nb("delnosrc.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "edit_mode": "delete" }),
        )
        .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("new_source"), "{message}");
                assert!(message.contains("edit_mode=delete"), "{message}");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    /// #856: a private `JACK_CONFIG_DIR` left the operator's real `~/.jack` covered by no arm, because
    /// the guard resolved one home. RED before the fix. The policy arm answers BEFORE the extension
    /// gate, so the file need not really be a notebook.
    #[tokio::test]
    async fn the_default_home_is_refused_while_the_config_dir_is_elsewhere() {
        use crate::policy_paths::test_support as support;
        let home = crate::scratch::ScratchDir::scratch("jack-nb-default-home");
        let cfg = crate::scratch::ScratchDir::scratch("jack-nb-default-cfg");
        let _inj = support::Injected::elsewhere(&home, &cfg);
        std::fs::create_dir_all(home.join(".jack")).unwrap();
        let target = home.join(".jack/settings.json");
        std::fs::write(&target, "{}").unwrap();
        let out = NotebookEdit::new(ledger::new_ledger())
            .call(
                json!({ "notebook_path": target.to_str().unwrap(), "cell_id": "aaa111",
                        "new_source": "x" }),
                &ctx(),
            )
            .await;
        let Outcome::Denied { reason, .. } = &out else {
            panic!("expected a guard denial, got {out:?}")
        };
        assert!(reason.contains("user settings file"), "{reason}");
    }

    #[tokio::test]
    async fn an_unread_notebook_is_refused_with_the_pinned_string() {
        let file = nb("unread.ipynb", &body());
        // Deliberately NOT recorded in the ledger.
        let out = NotebookEdit::new(ledger::new_ledger())
            .call(
                json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                        "new_source": "x" }),
                &ctx(),
            )
            .await;
        match out {
            Outcome::Error { message, .. } => assert_eq!(message, NOT_READ),
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_path_outside_the_workspace_is_denied() {
        let outside = nb("outside.ipynb", &body());
        let scoped = ToolContext {
            workspace_root: PathBuf::from("/nonexistent-workspace"),
            cwd: PathBuf::from("/nonexistent-workspace"),
            call_id: "nb1".into(),
            allowed_roots: Vec::new(),
            output: None,
            background: None,
            interviewer: None,
            cancelled: None,
            scratch_tmpdir: None,
            shim_path: None,
        };
        let tool = NotebookEdit::new(ledger::new_ledger());
        ledger::record(&tool.ledger, &outside);
        let out = tool
            .call(
                json!({ "notebook_path": outside.to_str().unwrap(), "cell_id": "aaa111",
                        "new_source": "x" }),
                &scoped,
            )
            .await;
        assert!(matches!(out, Outcome::Denied { .. }), "{out:?}");
        // #800 (Finding 1): an out-of-scope refusal never ran and no mode could grant it, so it
        // is refused-before-running — a conversion must not re-run it.
        assert!(
            out.is_guard_refused(),
            "an out-of-scope notebook edit is refused-before-running — got {out:?}"
        );
    }

    #[tokio::test]
    async fn a_non_ipynb_path_is_refused() {
        let file = nb("notanotebook.txt", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "new_source": "x" }),
        )
        .await;
        match out {
            Outcome::Error { message, .. } => assert!(message.contains(".ipynb"), "{message}"),
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_malformed_notebook_is_an_error_not_a_fall_through() {
        let file = nb("broken.ipynb", "{\"nbformat\": 4, \"cells\": {}}");
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "new_source": "x" }),
        )
        .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("does not parse"), "{message}")
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_unmatched_cell_id_names_the_id() {
        let file = nb("noid.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "zzz999",
                    "new_source": "x" }),
        )
        .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("zzz999"), "{message}");
                assert!(message.contains("no cell with id"), "{message}");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_bad_edit_mode_is_refused() {
        let file = nb("badmode.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "new_source": "x", "edit_mode": "replaceAll" }),
        )
        .await;
        match out {
            Outcome::Error { message, .. } => {
                assert!(message.contains("edit_mode"), "{message}");
                assert!(message.contains("replaceAll"), "{message}");
            }
            other => panic!("expected an error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn an_undeclared_cell_type_is_refused_but_a_raw_cell_can_still_be_edited() {
        let file = nb("rawtype.ipynb", &body());
        let refused = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "new_source": "x", "cell_type": "raw" }),
        )
        .await;
        assert!(matches!(refused, Outcome::Error { .. }), "{refused:?}");

        // A raw cell that already exists is still replaceable — the default keeps its type.
        let raw_cell = json!({
            "nbformat": 4, "nbformat_minor": 5, "metadata": {},
            "cells": [{ "cell_type": "raw", "id": "r1", "metadata": {}, "source": "old" }]
        })
        .to_string();
        let file = nb("rawexisting.ipynb", &raw_cell);
        let ok = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "r1",
                    "new_source": "new" }),
        )
        .await;
        assert!(matches!(ok, Outcome::Ok { .. }), "{ok:?}");
        assert_eq!(read(&file)["cells"][0]["cell_type"], "raw");
    }

    #[tokio::test]
    async fn a_deleted_last_cell_leaves_a_legal_empty_notebook() {
        let one = json!({
            "nbformat": 4, "nbformat_minor": 5, "metadata": {},
            "cells": [{ "cell_type": "code", "id": "solo", "metadata": {}, "source": "x" }]
        })
        .to_string();
        let file = nb("empty.ipynb", &one);
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "solo",
                    "edit_mode": "delete", "new_source": "" }),
        )
        .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let doc = read(&file);
        assert_eq!(doc["cells"], json!([]));
        // Still a notebook the read side can decode.
        assert!(notebook::parse(&std::fs::read_to_string(&file).unwrap()).is_some());
    }

    #[tokio::test]
    async fn untouched_fields_survive_a_replace() {
        let file = nb("survive.ipynb", &body());
        let out = run(
            &file,
            json!({ "notebook_path": file.to_str().unwrap(), "cell_id": "aaa111",
                    "new_source": "# New\n" }),
        )
        .await;
        assert!(matches!(out, Outcome::Ok { .. }), "{out:?}");
        let doc = read(&file);
        // The code cell this edit did not name keeps its outputs and execution_count.
        assert_eq!(doc["cells"][1]["execution_count"], 3);
        assert_eq!(doc["cells"][1]["outputs"][0]["text"], "hi\n");
        assert_eq!(doc["cells"][1]["id"], "bbb222");
        assert_eq!(doc["nbformat_minor"], 5);
    }
}
