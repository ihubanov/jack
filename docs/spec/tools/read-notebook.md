# `Read` on a Jupyter notebook (`.ipynb`) (#590)

Status: **implemented** in `crates/jack-tools/src/notebook.rs`, reached from `Read`
(`crates/jack-tools/src/read.rs`).

The `Read` description advertises that a `.ipynb` "returns all cells with their outputs, combining
code, text, and visualizations". The description's bytes are the captured contract and are not
edited here; this page records what Jack does to make that sentence true.

## 1. Provenance of this form

**Jack's own design.** No transcript of a notebook `Read` exists in `conformance/fixtures` — there is
no reference observation of one — so nothing below is a capture and nothing below is claimed as one.
The decoded text form is pinned by this page and by the tests in `notebook.rs`. The *input* shape it
decodes (nbformat's `nbformat`/`cells`/`source`/`outputs`) is the public Jupyter notebook format.

## 2. The rendered form

A notebook read returns text, in this shape:

```
Jupyter notebook: <abs path> (nbformat <N>, <M> cells)

--- cell 1 [markdown] id=<cell id> ---
<cell source>

--- cell 2 [code] ---
<cell source>

[output 1] stream (stdout)
<output text>
```

Rules:

- **Header** — the resolved file path, the `nbformat` version from the file, and the cell count.
- **One block per cell**, in file order: `--- cell <n> [<cell_type>]( id=… | cell_id=… ) ---`.
  The suffix is ` id=<id>` for an nbformat 4.5+ `id`, else ` cell_id=<cell_id>` for the legacy
  field, else absent. The two fields are never conflated: they are different fields from different
  versions, and a writer must be able to put each back where it came from.
- **Source** — rendered as text. nbformat permits either a string or a list of strings; both are
  joined into the text a human would see in the notebook, never shown as JSON.
- **`(empty cell)`** stands in for a cell whose source is empty or whitespace only, so a blank cell
  is named rather than left as an unexplained gap.
- **`(no outputs)`** follows a **code** cell that produced none. A markdown or raw cell never has
  outputs, so the absence is not mentioned for those.

## 3. Outputs

Every output of a code cell is rendered under `[output <n>]`, headed by its `output_type`.

- **`stream`** — `stream (<name>)` then the text (`stdout` / `stderr`).
- **`execute_result` / `display_data`** — headed by its `output_type`, then either the image note
  (§3.1) or the best available textual representation, in this order: `text/plain`,
  `text/markdown`, `text/html`, `application/json`. A bundle with none of them renders as
  `(no renderable data)` rather than being dropped silently.
- **`error`** — `error` then `ename: evalue`. The traceback's own lines carry ANSI escape
  sequences; those are deliberately **not** rendered, so no raw control bytes reach the model's
  context. The full traceback remains in the file.

### 3.1 Images are never inlined

A cell image output (`image/png`, `image/jpeg`, `image/gif`, `image/webp`, `image/svg+xml`) is
**never** rendered into the result. Its decoded size is estimated from the base64 length without
decoding (4 characters per 3 bytes; `image/svg+xml` is already plain text):

- **under the payload budget** — the line names the MIME type and the decoded size and says the
  payload is in the notebook JSON;
- **over the payload budget** — the payload is replaced by `jack_context::spill_marker`, the same
  marker an over-budget image `Read` produces (#546): what it was, how big, where it came from, and
  why it was cut. It does not promise a retrieval no tool can perform — the bytes live in the
  notebook file, which a re-read hits against the same budget.

The prototype is refused *before* paying to decode it, matching `image_outcome` (#546). This result
is text, so it is not base64-encoded as an image block and no part of a payload reaches the wire.

## 4. Bounds

- A single cell's source over `MAX_CELL_TEXT_CHARS` characters is cut, and the text says so and
  where the rest is.
- A single output over `MAX_OUTPUT_TEXT_CHARS` is cut the same way.
- The rendered result then goes through the ordinary `Read` window: `offset` and `limit` count
  **lines of the rendered text**, not cells, and the `[Read truncated: showing lines …]` note
  (#544) applies. The result is also subject to the usual `Read` spill threshold.

## 5. A file that does not parse is an ordinary read

A `.ipynb` whose bytes are not valid JSON, or whose `nbformat`/`cells` are missing or the wrong
shape, is **not** an error and gets no new error class: it falls through to the pre-existing
plain-text path, with the same ledger `record` and the same empty-file `<system-reminder>`. The
decision is by extension (`.ipynb`, case-insensitive) and then by content. A read of a real
notebook records the file in the read ledger exactly as a text read does, so a later `Edit` is
licensed; nothing about this path changes the read-before-write rule.
