//! `.ipynb` (Jupyter notebook) decoding for the `Read` tool (#590).
//!
//! The `Read` description advertises that a `.ipynb` "returns all cells with their outputs,
//! combining code, text, and visualizations". Reading the file as text returned the opposite of
//! that: the model got nbformat scaffolding, per-cell metadata and base64 image payloads instead of
//! cell source. This module turns the file into the form the description promises.
//!
//! ## Jack's own design, not a captured reference
//!
//! No transcript of a notebook `Read` exists under `conformance/fixtures`, so the decoded form
//! below is **Jack's design**, pinned by `docs/spec/tools/read-notebook.md` and the tests in this
//! module. It reproduces no observed bytes and claims none.
//!
//! ## Shape
//!
//! [`parse`] decodes into [`Notebook`] / [`Cell`] over [`serde_json::Value`] rather than typed
//! structs, so a field Jack has never seen — in any nbformat version — cannot make a notebook fail
//! to parse. Every cell keeps its original JSON in [`Cell::raw`], so a writer (#591) can serialise
//! back losslessly, and the nbformat 4.5+ `id` is kept distinct from the legacy `cell_id`.

use std::path::Path;

/// The most characters of a cell's `source` that are rendered into the read result.
///
/// A single cell may hold a megabyte of source; the model needs its shape, not the whole of it.
/// The cut is always stated in the text, never silent, and the full source stays in the file.
pub const MAX_CELL_TEXT_CHARS: usize = 16 * 1024;

/// The most characters of one cell output that are rendered into the read result.
///
/// Same rule as [`MAX_CELL_TEXT_CHARS`], smaller because an output is a result rather than the
/// author's work: a `text/plain` repr or a data dump is rarely worth more than a bounded slice.
pub const MAX_OUTPUT_TEXT_CHARS: usize = 4 * 1024;

/// Every image MIME key a notebook `data` bundle can carry, in the order they are preferred when a
/// cell produced more than one representation of the same figure.
const IMAGE_MIMES: [&str; 5] = [
    "image/png",
    "image/jpeg",
    "image/gif",
    "image/webp",
    "image/svg+xml",
];

/// Whether `path` names a Jupyter notebook, by extension.
///
/// The file's *content* decides the rest: a `.ipynb` that does not parse as one is read as plain
/// text by the caller, never failed.
#[must_use]
pub fn is_notebook_path(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("ipynb"))
}

/// A decoded Jupyter notebook: the format version and its cells, in file order.
#[derive(Debug, Clone, PartialEq)]
pub struct Notebook {
    /// The notebook's `nbformat` version (3 for the pre-4 JSON layout, 4 for the current one).
    pub nbformat: i64,
    /// The cells, in the order the notebook stores them.
    pub cells: Vec<Cell>,
}

/// One cell of a [`Notebook`], with its source kept as raw JSON and its original bytes retained.
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    /// The cell's `cell_type` (`code`, `markdown`, `raw`), verbatim from the file.
    pub cell_type: String,
    /// The nbformat 4.5+ `id`, when the notebook carries one.
    ///
    /// Kept separate from [`Self::cell_id`] on purpose: they are different fields from different
    /// nbformat versions, and a writer that conflated them would corrupt one or the other.
    pub id: Option<String>,
    /// The legacy (nbformat 4.0–4.4, and nbgrader's) `cell_id`, when the notebook carries one.
    pub cell_id: Option<String>,
    /// The cell's `source`: a JSON string, or the list of strings nbformat also allows.
    pub source: serde_json::Value,
    /// The cell's `outputs`, as they appear in the file: images stay base64, never decoded here.
    pub outputs: Vec<serde_json::Value>,
    /// The cell's original JSON, so a writer can round-trip it without reconstructing what it lost.
    pub raw: serde_json::Value,
}

/// A string field of a JSON object, if it is a string.
fn text_field<'a>(value: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(serde_json::Value::as_str)
}

impl Cell {
    /// Build a cell from its JSON, keeping every field it was given.
    fn from_value(raw: &serde_json::Value) -> Self {
        Self {
            cell_type: text_field(raw, "cell_type")
                .unwrap_or("unknown")
                .to_string(),
            id: text_field(raw, "id").map(str::to_string),
            cell_id: text_field(raw, "cell_id").map(str::to_string),
            source: raw
                .get("source")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
            outputs: raw
                .get("outputs")
                .and_then(serde_json::Value::as_array)
                .cloned()
                .unwrap_or_default(),
            raw: raw.clone(),
        }
    }

    /// The identity suffix a rendered cell header carries: `id` first, then the legacy `cell_id`.
    fn identity(&self) -> String {
        match (&self.id, &self.cell_id) {
            (Some(id), _) => format!(" id={id}"),
            (None, Some(cell_id)) => format!(" cell_id={cell_id}"),
            (None, None) => String::new(),
        }
    }
}

/// Decode a notebook from its file text, or `None` when the text is not one.
///
/// `None` is the signal for the caller to read the file as ordinary text: a `.ipynb` whose JSON is
/// malformed, or whose `nbformat`/`cells` are missing or the wrong shape, is an ordinary read. It
/// is deliberately not an error — the tool has no separate error class for a broken notebook.
#[must_use]
pub fn parse(text: &str) -> Option<Notebook> {
    let root: serde_json::Value = serde_json::from_str(text).ok()?;
    let nbformat = root.get("nbformat")?.as_i64()?;
    let entries = root.get("cells")?.as_array()?;
    let cells = entries.iter().map(Cell::from_value).collect();
    Some(Notebook { nbformat, cells })
}

/// The text of a notebook `source`/`text` field.
///
/// nbformat allows either a plain string or a list of strings (each keeping its own newline); both
/// forms appear in the wild and a decoder that handled only one would lose text silently. Any
/// other JSON value is rendered as its compact JSON form rather than dropped.
#[must_use]
pub fn source_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => parts.iter().filter_map(|p| p.as_str()).collect(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// Render `notebook` as the text a `Read` returns for it.
///
/// The form is pinned by `docs/spec/tools/read-notebook.md` §2: a header naming the file and its
/// format, then one `--- cell N [type] id=… ---` block per cell holding its source, then its
/// outputs. Image outputs are **never inlined**: under `budget` decoded bytes the line names the
/// payload and its size, and over it the payload is replaced by [`jack_context::spill_marker`] —
/// the same cut-and-say-so rule an image `Read` follows (#546).
///
/// `budget` is a parameter rather than read from the environment so a test can drive both image
/// branches without mutating process-wide state (the `image_outcome` precedent in `read.rs`).
#[must_use]
pub fn render(display: &str, notebook: &Notebook, budget: u64) -> String {
    let nb = notebook.nbformat;
    let count = notebook.cells.len();
    let mut out = format!("Jupyter notebook: {display} (nbformat {nb}, {count} cells)");
    for (index, cell) in notebook.cells.iter().enumerate() {
        let number = index + 1;
        let kind = &cell.cell_type;
        let identity = cell.identity();
        out.push_str(&format!("\n\n--- cell {number} [{kind}]{identity} ---"));
        let source = source_text(&cell.source);
        let has_source = !source.trim().is_empty();
        if has_source {
            out.push('\n');
            out.push_str(&clip(&source, MAX_CELL_TEXT_CHARS, "cell source"));
        } else {
            out.push_str("\n(empty cell)");
        }
        if cell.outputs.is_empty() {
            // A code cell that produced nothing says so; a markdown or raw cell never has
            // outputs, so the absence is not worth a line, and an empty cell that also produced
            // nothing is already named once.
            if cell.cell_type == "code" && has_source {
                out.push_str("\n(no outputs)");
            }
            continue;
        }
        for (i, output) in cell.outputs.iter().enumerate() {
            out.push_str(&format!("\n\n[output {}] ", i + 1));
            out.push_str(&output_block(output, display, budget));
        }
    }
    out
}

/// The text of one cell output, headed by its type.
fn output_block(output: &serde_json::Value, display: &str, budget: u64) -> String {
    match text_field(output, "output_type").unwrap_or("unknown") {
        "stream" => stream_block(output),
        "execute_result" | "display_data" => display_block(output, display, budget),
        "error" => error_block(output),
        other => format!("{other}\n{}", source_text(output)),
    }
}

/// A `stream` output: the stream's name and its bounded text.
fn stream_block(output: &serde_json::Value) -> String {
    let name = text_field(output, "name").unwrap_or("stdout");
    let text = source_text(&output.get("text").cloned().unwrap_or_default());
    let bounded = clip(&text, MAX_OUTPUT_TEXT_CHARS, "output");
    format!("stream ({name})\n{bounded}")
}

/// An `execute_result` / `display_data` output: its image, else its best textual repr.
fn display_block(output: &serde_json::Value, display: &str, budget: u64) -> String {
    let kind = text_field(output, "output_type").unwrap_or("display_data");
    let data = output.get("data").cloned().unwrap_or_default();
    if let Some((mime, payload)) = image_payload(&data) {
        return format!("{kind}\n{}", image_note(mime, payload, display, budget));
    }
    match repr_text(&data) {
        Some(text) => {
            let bounded = clip(&text, MAX_OUTPUT_TEXT_CHARS, "output");
            format!("{kind}\n{bounded}")
        }
        None => format!("{kind}\n(no renderable data)"),
    }
}

/// An `error` output: the exception's name and value.
///
/// The traceback's own lines carry ANSI escape sequences, which must never reach the model's
/// context as raw control bytes. The name and value are the useful part; the full traceback stays
/// in the notebook JSON, which [`Cell::raw`] retains.
fn error_block(output: &serde_json::Value) -> String {
    let ename = text_field(output, "ename").unwrap_or("error");
    let evalue = text_field(output, "evalue").unwrap_or_default();
    format!("error\n{ename}: {evalue}")
}

/// The best textual representation in a cell's `data` bundle, if it has one.
///
/// `text/plain` first (what a terminal would show), then markdown and HTML, then JSON. A bundle
/// holding only images returns `None`; [`image_payload`] is consulted before this.
fn repr_text(data: &serde_json::Value) -> Option<String> {
    let keys = [
        "text/plain",
        "text/markdown",
        "text/html",
        "application/json",
    ];
    for key in keys {
        if let Some(value) = data.get(key) {
            let text = source_text(value);
            if !text.trim().is_empty() {
                return Some(text);
            }
        }
    }
    None
}

/// The first image payload in a cell's `data` bundle, with its MIME key.
fn image_payload(data: &serde_json::Value) -> Option<(&'static str, &serde_json::Value)> {
    for mime in IMAGE_MIMES {
        if let Some(payload) = data.get(mime) {
            return Some((mime, payload));
        }
    }
    None
}

/// The decoded byte count of an image payload, without decoding it.
///
/// A base64 string is 4 characters per 3 bytes, so the budget can be judged from the encoded
/// length alone — the point of a budget is to refuse *before* paying to decode, the same order
/// `image_outcome` uses for a whole image file. `image/svg+xml` is not base64 and its length is
/// already the decoded size. The estimate is exact to within the ≤2 bytes of base64 padding.
fn decoded_bytes(mime: &str, payload: &serde_json::Value) -> u64 {
    let encoded = source_text(payload).len() as u64;
    if mime.ends_with("+xml") {
        encoded
    } else {
        encoded / 4 * 3
    }
}

/// The line that stands in for one image payload: its size, or the over-budget marker.
fn image_note(mime: &str, payload: &serde_json::Value, display: &str, budget: u64) -> String {
    let bytes = decoded_bytes(mime, payload);
    if jack_context::excess_over_budget(bytes, budget).is_some() {
        let location = format!(
            "It is stored inline in {display} as base64, so reading that file again meets \
             this same budget."
        );
        return jack_context::spill_marker(mime, bytes, budget, &location);
    }
    format!("{mime} ({bytes} bytes) - not inlined; the payload is in the notebook JSON.")
}

/// `text` limited to `max` characters, with the cut stated in the text when it had to happen.
fn clip(text: &str, max: usize, what: &str) -> String {
    match text.char_indices().nth(max) {
        Some((end, _)) => format!(
            "{}\n[.. {what} cut at {max} characters; the full text is in the notebook JSON]",
            &text[..end]
        ),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cell(cell_type: &str, source: &str) -> serde_json::Value {
        json!({ "cell_type": cell_type, "source": source, "metadata": {} })
    }

    #[test]
    fn a_notebook_parses_into_its_cells_with_every_field_kept() {
        let text = json!({
            "nbformat": 4,
            "nbformat_minor": 5,
            "metadata": { "kernelspec": { "name": "python3" } },
            "cells": [
                { "cell_type": "markdown", "id": "a1b2c3", "source": ["# Title\n", "Text."] },
                { "cell_type": "code", "id": "d4e5f6", "source": "print(1)\n", "outputs": [],
                  "execution_count": 1 }
            ]
        })
        .to_string();

        let notebook = parse(&text).expect("a notebook parses");
        assert_eq!(notebook.nbformat, 4);
        assert_eq!(notebook.cells.len(), 2);
        assert_eq!(notebook.cells[0].cell_type, "markdown");
        assert_eq!(notebook.cells[0].id.as_deref(), Some("a1b2c3"));
        // The list form joins as-is; the trailing newline each part carries is preserved.
        assert_eq!(source_text(&notebook.cells[0].source), "# Title\nText.");
        // `raw` is the cell's own JSON, so a writer can round-trip what the typed fields do not
        // name — `execution_count` here, and every field a future nbformat adds.
        assert_eq!(notebook.cells[1].raw["execution_count"], 1);
        assert_eq!(notebook.cells[1].raw["outputs"], json!([]));
    }

    #[test]
    fn id_and_cell_id_are_distinct_fields_and_never_collapsed() {
        let text = json!({
            "nbformat": 4,
            "cells": [{ "cell_type": "code", "cell_id": "legacy-7", "source": "x" }]
        })
        .to_string();
        let cell = &parse(&text).expect("parses").cells[0];
        assert_eq!(cell.id, None, "no 4.5+ id in this notebook");
        assert_eq!(cell.cell_id.as_deref(), Some("legacy-7"));
    }

    #[test]
    fn non_notebooks_return_none_rather_than_an_error() {
        // Each of these is an ordinary text file as far as `Read` is concerned.
        for text in [
            "not json at all",
            "{}",
            "[1, 2, 3]",
            r#"{"nbformat": "four", "cells": []}"#,
            r#"{"nbformat": 4, "cells": {}}"#,
            r#"{"cells": []}"#,
        ] {
            assert!(parse(text).is_none(), "expected None for {text:?}");
        }
    }

    #[test]
    fn render_emits_a_header_per_cell_and_its_source() {
        let notebook = Notebook {
            nbformat: 4,
            cells: vec![
                Cell::from_value(&cell("markdown", "# Title\nText.")),
                Cell::from_value(&json!({
                    "cell_type": "code", "id": "d4e5f6", "source": "print(1)\n",
                    "outputs": [{ "output_type": "stream", "name": "stdout", "text": "1\n" }]
                })),
            ],
        };
        let out = render("/w/nb.ipynb", &notebook, 5 * 1024 * 1024);

        assert!(
            out.starts_with("Jupyter notebook: /w/nb.ipynb (nbformat 4, 2 cells)"),
            "the header names the file and the format: {out}"
        );
        assert!(out.contains("--- cell 1 [markdown] ---"), "{out}");
        assert!(out.contains("# Title"), "markdown source is shown: {out}");
        assert!(
            out.contains("--- cell 2 [code] id=d4e5f6 ---"),
            "a code cell carries its id: {out}"
        );
        assert!(out.contains("[output 1] stream (stdout)\n1"), "{out}");
        // The scaffolding the defect handed the model must not come back.
        for scaffolding in ["\"cell_type\"", "\"metadata\"", "nbformat_minor", "{"] {
            assert!(
                !out.contains(scaffolding),
                "decoded output carries no nbformat scaffolding ({scaffolding}): {out}"
            );
        }
    }

    #[test]
    fn an_empty_cell_is_named_rather_than_left_blank() {
        let notebook = Notebook {
            nbformat: 4,
            cells: vec![
                Cell::from_value(&cell("code", "")),
                Cell::from_value(&cell("markdown", "   ")),
            ],
        };
        let out = render("nb.ipynb", &notebook, 1024);
        assert_eq!(
            out.matches("(empty cell)").count(),
            2,
            "an empty cell is named, not blank: {out}"
        );
    }

    #[test]
    fn a_code_cell_with_no_outputs_says_so() {
        let notebook = Notebook {
            nbformat: 4,
            cells: vec![Cell::from_value(&cell("code", "x = 1"))],
        };
        assert!(render("nb.ipynb", &notebook, 1024).contains("(no outputs)"));
    }

    #[test]
    fn an_over_budget_image_is_a_marker_and_its_bytes_are_never_inlined() {
        // 8 KiB of base64 - 6 KiB decoded, comfortably over a 1 KiB budget.
        let base64 = "A".repeat(8 * 1024);
        let notebook = Notebook {
            nbformat: 4,
            cells: vec![Cell::from_value(&json!({
                "cell_type": "code",
                "source": "plt.show()",
                "outputs": [{
                    "output_type": "display_data",
                    "data": { "image/png": base64, "text/plain": "<Figure>" }
                }]
            }))],
        };

        let over = render("nb.ipynb", &notebook, 1024);
        assert!(
            over.contains(jack_context::PAYLOAD_SPILL_TAG),
            "the cut is visible: {over}"
        );
        assert!(
            over.contains("6144 bytes decoded"),
            "the marker names the decoded size, not the encoded one: {over}"
        );
        assert!(
            over.contains("nb.ipynb"),
            "the marker names where the payload lives: {over}"
        );
        assert!(
            !over.contains(&"A".repeat(64)),
            "no part of the payload may be rendered: {over}"
        );

        // Under the budget the payload is still NOT inlined; the line names it and stops.
        let under = render("nb.ipynb", &notebook, 5 * 1024 * 1024);
        assert!(under.contains("image/png (6144 bytes)"), "{under}");
        assert!(under.contains("not inlined"), "{under}");
        assert!(
            !under.contains(&"A".repeat(64)),
            "an under-budget image is described, never inlined: {under}"
        );
    }

    #[test]
    fn a_traceback_is_reduced_to_its_name_and_value_so_no_ansi_escapes_travel() {
        let notebook = Notebook {
            nbformat: 4,
            cells: vec![Cell::from_value(&json!({
                "cell_type": "code",
                "source": "1/0",
                "outputs": [{
                    "output_type": "error", "ename": "ZeroDivisionError",
                    "evalue": "division by zero",
                    "traceback": ["\u{1b}[0;31m----\u{1b}[0m ZeroDivisionError"]
                }]
            }))],
        };
        let out = render("nb.ipynb", &notebook, 1024);
        assert!(
            out.contains("error\nZeroDivisionError: division by zero"),
            "{out}"
        );
        assert!(
            !out.contains('\u{1b}'),
            "no escape sequence reaches the model: {out:?}"
        );
    }

    #[test]
    fn a_long_cell_source_is_cut_and_the_cut_is_stated() {
        let long = "x".repeat(MAX_CELL_TEXT_CHARS + 10);
        let notebook = Notebook {
            nbformat: 4,
            cells: vec![Cell::from_value(&cell("code", &long))],
        };
        let out = render("nb.ipynb", &notebook, 1024);
        assert!(
            out.contains(&format!("cut at {MAX_CELL_TEXT_CHARS} characters")),
            "a cut source says so: {out}"
        );
        assert!(
            out.contains("the full text is in the notebook JSON"),
            "{out}"
        );
    }

    #[test]
    fn source_text_handles_every_nbformat_source_shape() {
        assert_eq!(source_text(&json!("a\nb")), "a\nb");
        assert_eq!(source_text(&json!(["a\n", "b"])), "a\nb");
        assert_eq!(source_text(&json!(null)), "");
        assert_eq!(
            source_text(&json!(7)),
            "7",
            "an unexpected shape is not lost"
        );
    }

    #[test]
    fn a_json_repr_is_shown_when_no_text_repr_exists() {
        let notebook = Notebook {
            nbformat: 4,
            cells: vec![Cell::from_value(&json!({
                "cell_type": "code",
                "source": "df",
                "outputs": [{ "output_type": "execute_result",
                              "data": { "application/json": { "rows": 2 } } }]
            }))],
        };
        let out = render("nb.ipynb", &notebook, 1024);
        assert!(out.contains("\"rows\":2"), "{out}");
    }

    #[test]
    fn only_a_dot_ipynb_extension_is_a_notebook() {
        assert!(is_notebook_path(Path::new("/w/nb.ipynb")));
        assert!(is_notebook_path(Path::new("/w/NB.IPYNB")));
        assert!(!is_notebook_path(Path::new("/w/nb.json")));
        assert!(!is_notebook_path(Path::new("/w/nb")));
    }
}
